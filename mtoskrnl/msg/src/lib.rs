// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Message routing: channels carrying base-proto bytes to endpoints,
//! channel-unique server fids and tags, synchronous calls, async requests
//! completed into the submitting thread's ring, and ordered Tflush (20A).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod client;
mod serve;

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use base_abi::{
    MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUFFER_TOO_SMALL, MTOS_ERR_BUSY, MTOS_ERR_CANCELLED, MTOS_ERR_INVALID_ARG,
    MTOS_ERR_NOT_FOUND, MTOS_OK, MTOS_OP_READ, MTOS_OP_WRITE, MTOS_TIMEOUT_INFINITE, MTOS_WAIT_PRIVATE, MtCompletion,
    MtStatus,
};
use base_proto::{
    ClientId, DEFAULT_MSIZE, HEADER_LEN, IOHDR, MAXWELEM, Msg, NO_FID, NO_TAG, PROTO_VERSION, Qid, ReqCtx, Stat,
    WalkResult, decode, encode, twalk,
};
use mtoskrnl_ke_ts::{self as ts, Mutex, Tid};

pub use client::{Reply, clunk_client, open_fids, send_client};
pub use serve::{Served, serve};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChannelId(pub u64);

/// The kernel's own identity, owner of mount root fids.
pub const KERNEL: ClientId = ClientId(0);

// The smallest msize that still fits a full Twalk or Rstat.
const MIN_MSIZE: u32 = 512;

/// What sits behind a channel: a built-in server, a sys-*.sys driver or a
/// Ring 3 server's pipe.
pub trait Endpoint: Send + Sync {
    /// Takes one encoded T-message. Returns the encoded reply now, or None
    /// if it will arrive later through reply().
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>>;
}

// So a static server can sit behind a channel.
impl<E: Endpoint + ?Sized> Endpoint for &'static E {
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        (**self).request(chan, ctx, req)
    }
}

enum Kind {
    Sync { done: Arc<AtomicU32>, reply: Option<Vec<u8>> },
    Async { tid: Tid, ctag: u16, op: u8, user_data: u64, dest: u64 },
    // A driver's own message: the reply goes to done with its tag, ctag.
    Client { client: ClientId, ctag: u16, done: Reply, effect: client::Effect },
}

struct Pending {
    kind: Kind,
    // For a Tflush: the server tag it flushes, settled before the Rflush.
    flushing: Option<u16>,
}

struct Chan {
    ep: Arc<dyn Endpoint>,
    msize: u32,
    // Server fid -> owning client.
    fids: BTreeMap<u32, ClientId>,
    next_fid: u32,
    tags: BTreeMap<u16, Pending>,
    next_tag: u16,
    // (submitting thread, its ring tag) -> server tag, for MtFlush.
    ctags: BTreeMap<(Tid, u16), u16>,
    // A driver client's own fids and tags -> the channel's.
    cfids: BTreeMap<(ClientId, u32), u32>,
    dtags: BTreeMap<(ClientId, u16), u16>,
}

/// Read data held in the kernel until the submitting thread drains its
/// completion (17A): unmapping the destination meanwhile cannot hurt the
/// kernel.
pub struct Bounce {
    pub data: Vec<u8>,
    pub dest: u64,
}

struct State {
    chans: BTreeMap<u64, Chan>,
    next: u64,
    bounce: BTreeMap<(Tid, u16), Bounce>,
}

// Rank 20 (mtoskrnl-design.md §4.1); never held across an endpoint call.
static STATE: Mutex<State> = Mutex::new(20, State { chans: BTreeMap::new(), next: 0, bounce: BTreeMap::new() });

enum Done {
    Wake(Arc<AtomicU32>),
    Complete(Tid, MtCompletion),
    Client(Reply, Vec<u8>),
}

/// Encodes m with tag, failing if it does not fit msize.
pub(crate) fn encode_vec(tag: u16, m: &Msg, msize: u32) -> Result<Vec<u8>, MtStatus> {
    let mut buf = vec![0; 512.min(msize as usize)];
    let n = match encode(tag, m, &mut buf) {
        Err(MTOS_ERR_BUFFER_TOO_SMALL) if buf.len() < msize as usize => {
            buf = vec![0; msize as usize];
            encode(tag, m, &mut buf)?
        }
        r => r?,
    };
    buf.truncate(n);
    Ok(buf)
}

pub fn rerror(tag: u16, status: MtStatus) -> Vec<u8> {
    encode_vec(tag, &Msg::Rerror { status, diag: "" }, MIN_MSIZE).expect("msg: Rerror fits")
}

impl Chan {
    fn alloc_tag(&mut self) -> Result<u16, MtStatus> {
        for _ in 0..=u16::MAX {
            let t = self.next_tag;
            self.next_tag = self.next_tag.wrapping_add(1);
            if t != NO_TAG && !self.tags.contains_key(&t) {
                return Ok(t);
            }
        }
        Err(MTOS_ERR_BUSY)
    }

    fn alloc_fid(&mut self, client: ClientId) -> Result<u32, MtStatus> {
        for _ in 0..=u32::MAX {
            let f = self.next_fid;
            self.next_fid = self.next_fid.wrapping_add(1);
            if f != NO_FID && !self.fids.contains_key(&f) {
                self.fids.insert(f, client);
                return Ok(f);
            }
        }
        Err(MTOS_ERR_BUSY)
    }

    /// Takes one reply. Returns what to wake once the lock is dropped.
    fn deliver(&mut self, reply: Vec<u8>, bounce: &mut BTreeMap<(Tid, u16), Bounce>) -> Result<Vec<Done>, MtStatus> {
        if reply.len() < HEADER_LEN {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        let tag = u16::from_le_bytes([reply[5], reply[6]]);
        // Late replies (the request was flushed) and strays are dropped.
        let Some(p) = self.tags.get(&tag) else {
            return Ok(Vec::new());
        };
        if matches!(p.kind, Kind::Sync { reply: Some(_), .. }) {
            return Ok(Vec::new());
        }
        // An endpoint hands over exactly one message.
        let size = u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]) as usize;
        let reply = match decode(&reply, self.msize) {
            Ok(_) if size == reply.len() => reply,
            Ok(_) => rerror(tag, MTOS_ERR_BAD_FORMAT),
            Err(e) => rerror(tag, e),
        };
        let mut done = Vec::new();
        if let Some(old) = p.flushing {
            self.settle(old, None, bounce, &mut done);
        }
        self.settle(tag, Some(reply), bounce, &mut done);
        Ok(done)
    }

    /// Settles tag with reply, or as cancelled if None.
    fn settle(&mut self, tag: u16, reply: Option<Vec<u8>>, bounce: &mut BTreeMap<(Tid, u16), Bounce>, done: &mut Vec<Done>) {
        let Some(p) = self.tags.get_mut(&tag) else {
            return;
        };
        match &mut p.kind {
            Kind::Sync { done: flag, reply: r } => {
                if r.is_none() {
                    *r = Some(reply.unwrap_or_else(|| rerror(tag, MTOS_ERR_CANCELLED)));
                    done.push(Done::Wake(flag.clone()));
                }
            }
            &mut Kind::Async { tid, ctag, op, user_data, dest } => {
                self.tags.remove(&tag);
                self.ctags.remove(&(tid, ctag));
                let mut c = MtCompletion { tag: ctag, op, flags: 0, status: MTOS_ERR_CANCELLED, user_data, bytes: 0, reserved: 0 };
                if let Some(r) = &reply {
                    match decode(r, self.msize) {
                        Ok((_, Msg::Rread { data })) if op == MTOS_OP_READ => {
                            c.status = MTOS_OK;
                            c.bytes = data.len() as u64;
                            bounce.insert((tid, ctag), Bounce { data: data.to_vec(), dest });
                        }
                        Ok((_, Msg::Rwrite { count })) if op == MTOS_OP_WRITE => {
                            c.status = MTOS_OK;
                            c.bytes = count as u64;
                        }
                        Ok((_, Msg::Rerror { status, .. })) => c.status = status,
                        _ => c.status = MTOS_ERR_BAD_FORMAT,
                    }
                }
                done.push(Done::Complete(tid, c));
            }
            Kind::Client { .. } => {
                if let Some(Pending { kind: Kind::Client { client, ctag, done: f, effect }, .. }) = self.tags.remove(&tag) {
                    let r = self.settle_client(tag, client, ctag, effect, reply);
                    done.push(Done::Client(f, r));
                }
            }
        }
    }
}

fn finish(done: Vec<Done>) {
    for d in done {
        match d {
            Done::Wake(flag) => {
                flag.store(1, Ordering::Release);
                let _ = ts::futex_wake(0, flag.as_ptr() as usize, MTOS_WAIT_PRIVATE, u32::MAX);
            }
            Done::Complete(tid, c) => {
                let _ = ts::ring_complete(tid, c);
            }
            Done::Client(f, r) => f(r),
        }
    }
}

/// Delivers a reply that an endpoint produces after request() returned None.
pub fn reply(chan: ChannelId, reply: Vec<u8>) -> Result<(), MtStatus> {
    let done = {
        let mut st = STATE.lock();
        let State { chans, bounce, .. } = &mut *st;
        chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?.deliver(reply, bounce)?
    };
    finish(done);
    Ok(())
}

fn send(chan: ChannelId, ctx: ReqCtx, ep: Arc<dyn Endpoint>, req: Vec<u8>) -> Result<(), MtStatus> {
    match ep.request(chan, ctx, &req) {
        Some(r) => reply(chan, r),
        None => Ok(()),
    }
}

/// Sends m and waits for its reply, returned encoded. Rerror becomes Err.
fn rpc(chan: ChannelId, client: ClientId, m: &Msg, flushing: Option<u16>) -> Result<Vec<u8>, MtStatus> {
    let done = Arc::new(AtomicU32::new(0));
    let (ep, tag, req) = {
        let mut st = STATE.lock();
        let c = st.chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?;
        let tag = if matches!(m, Msg::Tversion { .. }) { NO_TAG } else { c.alloc_tag()? };
        if c.tags.contains_key(&tag) {
            return Err(MTOS_ERR_BUSY);
        }
        let req = encode_vec(tag, m, c.msize)?;
        c.tags.insert(tag, Pending { kind: Kind::Sync { done: done.clone(), reply: None }, flushing });
        (c.ep.clone(), tag, req)
    };
    let sent = send(chan, ReqCtx { client, tag }, ep, req);
    if sent.is_ok() {
        while done.load(Ordering::Acquire) == 0 {
            let same = || done.load(Ordering::Acquire) == 0;
            let _ = ts::futex_wait(0, done.as_ptr() as usize, MTOS_WAIT_PRIVATE, &same, MTOS_TIMEOUT_INFINITE);
        }
    }
    let mut st = STATE.lock();
    let c = st.chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?;
    let p = c.tags.remove(&tag);
    sent?;
    let Some(Pending { kind: Kind::Sync { reply: Some(r), .. }, .. }) = p else {
        return Err(MTOS_ERR_BAD_FORMAT);
    };
    match decode(&r, c.msize)?.1 {
        Msg::Rerror { status, .. } => Err(status),
        _ => Ok(r),
    }
}

/// Calls m and hands the decoded reply to f.
fn call<R>(chan: ChannelId, client: ClientId, m: &Msg, f: impl FnOnce(Msg) -> Option<R>) -> Result<R, MtStatus> {
    let r = rpc(chan, client, m, None)?;
    let msize = STATE.lock().chans.get(&chan.0).map_or(DEFAULT_MSIZE, |c| c.msize);
    f(decode(&r, msize)?.1).ok_or(MTOS_ERR_BAD_FORMAT)
}

/// Registers an endpoint and negotiates the version (Tversion) with it.
pub fn open_channel(ep: Arc<dyn Endpoint>) -> Result<ChannelId, MtStatus> {
    let id = {
        let mut st = STATE.lock();
        st.next += 1;
        let id = st.next;
        let c = Chan {
            ep,
            msize: DEFAULT_MSIZE,
            fids: BTreeMap::new(),
            next_fid: 0,
            tags: BTreeMap::new(),
            next_tag: 0,
            ctags: BTreeMap::new(),
            cfids: BTreeMap::new(),
            dtags: BTreeMap::new(),
        };
        st.chans.insert(id, c);
        ChannelId(id)
    };
    let m = Msg::Tversion { msize: DEFAULT_MSIZE, version: PROTO_VERSION };
    let r = call(id, KERNEL, &m, |r| match r {
        Msg::Rversion { msize, version } if version == PROTO_VERSION && (MIN_MSIZE..=DEFAULT_MSIZE).contains(&msize) => {
            Some(msize)
        }
        _ => None,
    });
    let mut st = STATE.lock();
    match r {
        Ok(msize) => {
            st.chans.get_mut(&id.0).ok_or(MTOS_ERR_NOT_FOUND)?.msize = msize;
            Ok(id)
        }
        Err(e) => {
            st.chans.remove(&id.0);
            Err(e)
        }
    }
}

pub fn msize(chan: ChannelId) -> Result<u32, MtStatus> {
    STATE.lock().chans.get(&chan.0).map(|c| c.msize).ok_or(MTOS_ERR_NOT_FOUND)
}

fn new_fid(chan: ChannelId, client: ClientId) -> Result<u32, MtStatus> {
    STATE.lock().chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?.alloc_fid(client)
}

fn free_fid(chan: ChannelId, fid: u32) {
    if let Some(c) = STATE.lock().chans.get_mut(&chan.0) {
        c.fids.remove(&fid);
    }
}

pub fn attach(chan: ChannelId, client: ClientId, args: &[u8]) -> Result<(u32, Qid), MtStatus> {
    let fid = new_fid(chan, client)?;
    let r = call(chan, client, &Msg::Tattach { fid, args }, |r| match r {
        Msg::Rattach { qid } => Some(qid),
        _ => None,
    });
    match r {
        Ok(qid) => Ok((fid, qid)),
        Err(e) => {
            free_fid(chan, fid);
            Err(e)
        }
    }
}

/// Walks from fid into a new server fid. Returns the new fid only when
/// every name was walked (or names is empty: a clone); a partial walk
/// leaves it unbound.
pub fn walk(chan: ChannelId, client: ClientId, fid: u32, names: &[&str]) -> Result<(Option<u32>, WalkResult), MtStatus> {
    if names.len() > MAXWELEM {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let new = new_fid(chan, client)?;
    let r = call(chan, client, &twalk(fid, new, names)?, |r| match r {
        Msg::Rwalk(w) if w.qids().len() <= names.len() => Some(w),
        _ => None,
    });
    match r {
        Ok(w) if w.qids().len() == names.len() => Ok((Some(new), w)),
        r => {
            free_fid(chan, new);
            r.map(|w| (None, w))
        }
    }
}

pub fn open(chan: ChannelId, client: ClientId, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
    call(chan, client, &Msg::Topen { fid, mode }, |r| match r {
        Msg::Ropen { qid, iounit } => Some((qid, iounit)),
        _ => None,
    })
}

/// Creates name under the directory fid, which then refers to the new entry.
pub fn create(chan: ChannelId, client: ClientId, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), MtStatus> {
    call(chan, client, &Msg::Tcreate { fid, name, mode, kind }, |r| match r {
        Msg::Rcreate { qid, iounit } => Some((qid, iounit)),
        _ => None,
    })
}

/// The largest count a Tread or Twrite on chan can carry.
pub fn iounit(chan: ChannelId) -> Result<u32, MtStatus> {
    Ok(msize(chan)? - IOHDR)
}

pub fn read(chan: ChannelId, client: ClientId, fid: u32, offset: u64, count: u32) -> Result<Vec<u8>, MtStatus> {
    let count = count.min(iounit(chan)?);
    call(chan, client, &Msg::Tread { fid, offset, count }, |r| match r {
        Msg::Rread { data } if data.len() <= count as usize => Some(data.to_vec()),
        _ => None,
    })
}

pub fn write(chan: ChannelId, client: ClientId, fid: u32, offset: u64, data: &[u8]) -> Result<u32, MtStatus> {
    let data = &data[..data.len().min(iounit(chan)? as usize)];
    call(chan, client, &Msg::Twrite { fid, offset, data }, |r| match r {
        Msg::Rwrite { count } if count as usize <= data.len() => Some(count),
        _ => None,
    })
}

pub fn stat(chan: ChannelId, client: ClientId, fid: u32) -> Result<Stat, MtStatus> {
    call(chan, client, &Msg::Tstat { fid }, |r| match r {
        Msg::Rstat(s) => Some(s),
        _ => None,
    })
}

pub fn wstat(chan: ChannelId, client: ClientId, fid: u32, stat: &Stat) -> Result<(), MtStatus> {
    call(chan, client, &Msg::Twstat { fid, stat: *stat }, |r| matches!(r, Msg::Rwstat).then_some(()))
}

pub fn shutdown(chan: ChannelId, client: ClientId, fid: u32, how: u8) -> Result<(), MtStatus> {
    call(chan, client, &Msg::Tshutdown { fid, how }, |r| matches!(r, Msg::Rshutdown).then_some(()))
}

/// Asks for a shared ring section; the section id stays opaque here and is
/// resolved by MtMapRing.
pub fn ring(chan: ChannelId, client: ClientId, fid: u32, tx_bytes: u32, rx_bytes: u32) -> Result<(u64, u32), MtStatus> {
    call(chan, client, &Msg::Tring { fid, tx_bytes, rx_bytes }, |r| match r {
        Msg::Rring { section_id, flags } => Some((section_id, flags)),
        _ => None,
    })
}

/// Releases fid; it is gone whatever the server says.
pub fn clunk(chan: ChannelId, client: ClientId, fid: u32) -> Result<(), MtStatus> {
    let r = call(chan, client, &Msg::Tclunk { fid }, |r| matches!(r, Msg::Rclunk).then_some(()));
    free_fid(chan, fid);
    r
}

/// Removes the file behind fid; fid is clunked even on error.
pub fn remove(chan: ChannelId, client: ClientId, fid: u32) -> Result<(), MtStatus> {
    let r = call(chan, client, &Msg::Tremove { fid }, |r| matches!(r, Msg::Rremove).then_some(()));
    free_fid(chan, fid);
    r
}

/// Starts an async request for the current thread under ctag, a tag it
/// reserved in its completion ring.
fn submit(chan: ChannelId, client: ClientId, m: &Msg, ctag: u16, op: u8, user_data: u64, dest: u64) -> Result<(), MtStatus> {
    let tid = ts::current();
    let (ep, tag, req) = {
        let mut st = STATE.lock();
        let c = st.chans.get_mut(&chan.0).ok_or(MTOS_ERR_NOT_FOUND)?;
        if c.ctags.contains_key(&(tid, ctag)) {
            return Err(MTOS_ERR_BUSY);
        }
        let tag = c.alloc_tag()?;
        let req = encode_vec(tag, m, c.msize)?;
        let kind = Kind::Async { tid, ctag, op, user_data, dest };
        c.tags.insert(tag, Pending { kind, flushing: None });
        c.ctags.insert((tid, ctag), tag);
        (c.ep.clone(), tag, req)
    };
    send(chan, ReqCtx { client, tag }, ep, req)
}

/// Async Tread. The data waits in a bounce buffer for take_bounce; dest is
/// the user address to copy it to then.
#[allow(clippy::too_many_arguments)]
pub fn read_async(
    chan: ChannelId,
    client: ClientId,
    fid: u32,
    offset: u64,
    count: u32,
    ctag: u16,
    user_data: u64,
    dest: u64,
) -> Result<(), MtStatus> {
    let count = count.min(iounit(chan)?);
    submit(chan, client, &Msg::Tread { fid, offset, count }, ctag, MTOS_OP_READ, user_data, dest)
}

/// Async Twrite; data is copied into the request, so the caller's buffer
/// is free once this returns.
#[allow(clippy::too_many_arguments)]
pub fn write_async(
    chan: ChannelId,
    client: ClientId,
    fid: u32,
    offset: u64,
    data: &[u8],
    ctag: u16,
    user_data: u64,
) -> Result<(), MtStatus> {
    let data = &data[..data.len().min(iounit(chan)? as usize)];
    submit(chan, client, &Msg::Twrite { fid, offset, data }, ctag, MTOS_OP_WRITE, user_data, 0)
}

/// Cancels the current thread's async request ctag, on whatever channel it
/// went to. Once this returns, its completion (normal or
/// MTOS_ERR_CANCELLED) has been posted.
pub fn flush(client: ClientId, ctag: u16) -> Result<(), MtStatus> {
    let tid = ts::current();
    let found = STATE.lock().chans.iter().find_map(|(&id, c)| c.ctags.get(&(tid, ctag)).map(|&t| (ChannelId(id), t)));
    let Some((chan, old)) = found else {
        return Ok(());
    };
    let r = rpc(chan, client, &Msg::Tflush { old_tag: old }, Some(old));
    // A server that answers Rerror instead of Rflush still ends the request.
    let done = {
        let mut st = STATE.lock();
        let State { chans, bounce, .. } = &mut *st;
        let mut done = Vec::new();
        if let Some(c) = chans.get_mut(&chan.0) {
            c.settle(old, None, bounce, &mut done);
        }
        done
    };
    finish(done);
    r.map(|_| ())
}

/// The read data of a completed async request, once.
pub fn take_bounce(tid: Tid, ctag: u16) -> Option<Bounce> {
    STATE.lock().bounce.remove(&(tid, ctag))
}

#[cfg(test)]
mod tests;
