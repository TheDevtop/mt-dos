// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Drivers as clients (sys-fat -> \srv\blk0): a driver writes whole
//! messages with fids and tags of its own choosing. Each is mapped through
//! a table per (client, channel) to channel-unique ones on the way out,
//! and the reply goes back with the driver's tag.

use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUSY, MTOS_ERR_CANCELLED, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{ClientId, MAX_MSIZE, Msg, NO_TAG, PROTO_VERSION, ReqCtx, decode};

use crate::{Chan, ChannelId, Kind, Pending, STATE, clunk, encode_vec, rerror, send};

/// Where a driver's reply goes: the whole message, its tag the driver's.
pub type Reply = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

// What the reply decides about the client's fids.
pub(crate) enum Effect {
    None,
    // A new fid, kept if the attach works.
    Attach(u32),
    // new_fid, kept if all n names are walked.
    Walk(u32, usize),
    // Gone whatever the answer.
    Clunk(u32),
}

impl Chan {
    fn cfid(&self, client: ClientId, fid: u32) -> Result<u32, MtStatus> {
        self.cfids.get(&(client, fid)).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn new_cfid(&mut self, client: ClientId, fid: u32) -> Result<u32, MtStatus> {
        if self.cfids.contains_key(&(client, fid)) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let s = self.alloc_fid(client)?;
        self.cfids.insert((client, fid), s);
        Ok(s)
    }

    fn drop_cfid(&mut self, client: ClientId, fid: u32) {
        if let Some(s) = self.cfids.remove(&(client, fid)) {
            self.fids.remove(&s);
        }
    }

    /// Ends a client request: applies effect for reply (None: cancelled)
    /// and returns the reply as the client sees it.
    pub(crate) fn settle_client(&mut self, tag: u16, client: ClientId, ctag: u16, effect: Effect, reply: Option<Vec<u8>>) -> Vec<u8> {
        self.dtags.remove(&(client, ctag));
        let mut r = reply.unwrap_or_else(|| rerror(tag, MTOS_ERR_CANCELLED));
        let m = decode(&r, self.msize).map(|(_, m)| m);
        match effect {
            Effect::Attach(f) if !matches!(m, Ok(Msg::Rattach { .. })) => self.drop_cfid(client, f),
            Effect::Walk(f, n) if !matches!(m, Ok(Msg::Rwalk(w)) if w.nwqid as usize == n) => self.drop_cfid(client, f),
            Effect::Clunk(f) => self.drop_cfid(client, f),
            _ => {}
        }
        r[5..7].copy_from_slice(&ctag.to_le_bytes());
        r
    }
}

fn local(tag: u16, m: &Msg) -> Vec<u8> {
    encode_vec(tag, m, MAX_MSIZE).unwrap_or_else(|e| rerror(tag, e))
}

/// Sends req, one whole T-message from client using its own fids and
/// tags, on chan. The reply goes to done. Tversion, and a Tflush of
/// nothing in flight, are answered at once.
pub fn send_client(chan: ChannelId, client: ClientId, req: &[u8], done: Reply) -> Result<(), MtStatus> {
    let (h, mut m) = decode(req, MAX_MSIZE)?;
    let ctag = h.tag;
    let (ep, tag, out) = {
        let mut st = STATE.lock();
        let c = st.chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?;
        if let Msg::Tversion { msize, .. } = m {
            let r = local(NO_TAG, &Msg::Rversion { msize: msize.min(c.msize), version: PROTO_VERSION });
            drop(st);
            done(r);
            return Ok(());
        }
        if c.dtags.contains_key(&(client, ctag)) {
            return Err(MTOS_ERR_BUSY);
        }
        let mut flushing = None;
        // Look everything up first: nothing changes until the fid below.
        let mut effect = Effect::None;
        let mut fresh = None;
        match &mut m {
            Msg::Tattach { fid, .. } => fresh = Some(*fid),
            Msg::Twalk { fid, new_fid, nwname, .. } => {
                let old = *fid;
                *fid = c.cfid(client, old)?;
                if *new_fid == old {
                    *new_fid = *fid;
                } else {
                    effect = Effect::Walk(*new_fid, *nwname as usize);
                    fresh = Some(*new_fid);
                }
            }
            Msg::Tclunk { fid } | Msg::Tremove { fid } => {
                effect = Effect::Clunk(*fid);
                *fid = c.cfid(client, *fid)?;
            }
            Msg::Topen { fid, .. }
            | Msg::Tcreate { fid, .. }
            | Msg::Tread { fid, .. }
            | Msg::Twrite { fid, .. }
            | Msg::Tstat { fid }
            | Msg::Twstat { fid, .. }
            | Msg::Tshutdown { fid, .. }
            | Msg::Tring { fid, .. } => *fid = c.cfid(client, *fid)?,
            Msg::Tflush { old_tag } => match c.dtags.get(&(client, *old_tag)) {
                Some(&t) => {
                    flushing = Some(t);
                    *old_tag = t;
                }
                None => {
                    drop(st);
                    done(local(ctag, &Msg::Rflush));
                    return Ok(());
                }
            },
            _ => return Err(MTOS_ERR_BAD_FORMAT),
        }
        let tag = c.alloc_tag()?;
        if let Some(f) = fresh {
            let s = c.new_cfid(client, f)?;
            match &mut m {
                Msg::Tattach { fid, .. } => {
                    *fid = s;
                    effect = Effect::Attach(f);
                }
                Msg::Twalk { new_fid, .. } => *new_fid = s,
                _ => {}
            }
        }
        let out = match encode_vec(tag, &m, c.msize) {
            Ok(b) => b,
            Err(e) => {
                if let Some(f) = fresh {
                    c.drop_cfid(client, f);
                }
                return Err(e);
            }
        };
        c.tags.insert(tag, Pending { kind: Kind::Client { client, ctag, done, effect }, flushing });
        c.dtags.insert((client, ctag), tag);
        (c.ep.clone(), tag, out)
    };
    send(chan, ReqCtx { client, tag }, ep, out)
}

/// Fids open on chan, whoever holds them.
pub fn open_fids(chan: ChannelId) -> usize {
    STATE.lock().chans.get(&chan.0).map_or(0, |c| c.fids.len())
}

/// Clunks every fid client opened on chan through send_client.
pub fn clunk_client(chan: ChannelId, client: ClientId) {
    let fids: Vec<u32> = {
        let mut st = STATE.lock();
        let Some(c) = st.chans.get_mut(&chan.0) else {
            return;
        };
        let mine: Vec<(ClientId, u32)> = c.cfids.keys().filter(|k| k.0 == client).copied().collect();
        mine.iter().filter_map(|k| c.cfids.remove(k)).collect()
    };
    for f in fids {
        let _ = clunk(chan, client, f);
    }
}
