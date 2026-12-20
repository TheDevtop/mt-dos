// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs a synchronous base-proto Server as a channel endpoint.

use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_CANCELLED, MTOS_ERR_NOT_FOUND, MTOS_ERR_WOULD_BLOCK, MtStatus};
use base_proto::{HEADER_LEN, IOHDR, MAX_MSIZE, Msg, NO_TAG, ReqCtx, Server, Stat, decode};
use mtoskrnl_ke_ts::Mutex;

use crate::{ChannelId, Endpoint, encode_vec, rerror};

struct Parked {
    chan: ChannelId,
    ctx: ReqCtx,
    req: Vec<u8>,
}

/// A built-in server behind a channel. Its state lock has rank 15: it may
/// call into msg (20) but not take process or namespace locks.
///
/// A request the server answers with MTOS_ERR_WOULD_BLOCK is parked, not
/// answered, and served again after every later request and every with():
/// that is how a pipe or console read waits for data.
pub struct Served<S>(Mutex<(S, Vec<Parked>)>);

impl<S> Served<S> {
    pub const fn new(s: S) -> Served<S> {
        Served(Mutex::new(15, (s, Vec::new())))
    }
}

impl<S: Server> Served<S> {
    /// Runs f on the server, then answers the parked requests f unblocked.
    pub fn with<R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        let mut g = self.0.lock();
        let r = f(&mut g.0);
        retry(&mut g);
        r
    }
}

fn blocked(reply: &[u8]) -> bool {
    matches!(decode(reply, MAX_MSIZE), Ok((_, Msg::Rerror { status: MTOS_ERR_WOULD_BLOCK, .. })))
}

// Answering one parked request can unblock another (a read frees room
// for a write), so go round until nothing moves.
fn retry<S: Server>(g: &mut (S, Vec<Parked>)) {
    let (s, parked) = g;
    loop {
        let mut moved = false;
        let mut i = 0;
        while i < parked.len() {
            let r = serve(s, parked[i].ctx, &parked[i].req);
            if blocked(&r) {
                i += 1;
                continue;
            }
            let p = parked.remove(i);
            let _ = crate::reply(p.chan, r);
            moved = true;
        }
        if !moved {
            return;
        }
    }
}

impl<S: Server + Send> Endpoint for Served<S> {
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        let mut g = self.0.lock();
        // A parked request being flushed settles before the Rflush (20A).
        if let Ok((_, Msg::Tflush { old_tag })) = decode(req, MAX_MSIZE) {
            if let Some(i) = g.1.iter().position(|p| p.chan == chan && p.ctx.tag == old_tag) {
                g.1.remove(i);
                let _ = crate::reply(chan, rerror(old_tag, MTOS_ERR_CANCELLED));
            }
        }
        let r = serve(&mut g.0, ctx, req);
        if blocked(&r) {
            g.1.push(Parked { chan, ctx, req: req.to_vec() });
            return None;
        }
        retry(&mut g);
        Some(r)
    }
}

/// Decodes one T-message, calls s, and encodes its reply.
pub fn serve(s: &mut dyn Server, ctx: ReqCtx, req: &[u8]) -> Vec<u8> {
    let (h, m) = match decode(req, MAX_MSIZE) {
        Ok(x) => x,
        Err(e) => {
            let tag = if req.len() >= HEADER_LEN { u16::from_le_bytes([req[5], req[6]]) } else { NO_TAG };
            return rerror(tag, e);
        }
    };
    let tag = h.tag;
    let enc = |m: &Msg| encode_vec(tag, m, MAX_MSIZE);
    let r: Result<Vec<u8>, MtStatus> = match m {
        Msg::Tversion { msize, version } => {
            s.version(ctx, msize, version).and_then(|(msize, version)| enc(&Msg::Rversion { msize, version }))
        }
        Msg::Tattach { fid, args } => s.attach(ctx, fid, args).and_then(|qid| enc(&Msg::Rattach { qid })),
        Msg::Tflush { old_tag } => s.flush(ctx, old_tag).and_then(|_| enc(&Msg::Rflush)),
        Msg::Twalk { fid, new_fid, nwname, wname } => {
            let names = &wname[..nwname as usize];
            match s.walk(ctx, fid, new_fid, names) {
                Ok(w) if !names.is_empty() && w.nwqid == 0 => Err(MTOS_ERR_NOT_FOUND),
                Ok(w) => enc(&Msg::Rwalk(w)),
                Err(e) => Err(e),
            }
        }
        Msg::Topen { fid, mode } => s.open(ctx, fid, mode).and_then(|(qid, iounit)| enc(&Msg::Ropen { qid, iounit })),
        Msg::Tcreate { fid, name, mode, kind } => {
            s.create(ctx, fid, name, mode, kind).and_then(|(qid, iounit)| enc(&Msg::Rcreate { qid, iounit }))
        }
        Msg::Tread { fid, offset, count } => {
            let mut buf = vec![0; count.min(MAX_MSIZE - IOHDR) as usize];
            s.read(ctx, fid, offset, &mut buf).and_then(|n| enc(&Msg::Rread { data: &buf[..n.min(buf.len())] }))
        }
        Msg::Twrite { fid, offset, data } => {
            s.write(ctx, fid, offset, data).and_then(|n| enc(&Msg::Rwrite { count: n.min(data.len()) as u32 }))
        }
        Msg::Tclunk { fid } => s.clunk(ctx, fid).and_then(|_| enc(&Msg::Rclunk)),
        Msg::Tremove { fid } => s.remove(ctx, fid).and_then(|_| enc(&Msg::Rremove)),
        Msg::Tstat { fid } => {
            let mut st = Stat::unset();
            s.stat(ctx, fid, &mut st).and_then(|_| enc(&Msg::Rstat(st)))
        }
        Msg::Twstat { fid, stat } => s.wstat(ctx, fid, &stat).and_then(|_| enc(&Msg::Rwstat)),
        Msg::Tshutdown { fid, how } => s.shutdown(ctx, fid, how).and_then(|_| enc(&Msg::Rshutdown)),
        Msg::Tring { fid, tx_bytes, rx_bytes } => s
            .attach_ring(ctx, fid, tx_bytes, rx_bytes)
            .and_then(|(section_id, flags)| enc(&Msg::Rring { section_id, flags })),
        _ => Err(MTOS_ERR_BAD_FORMAT),
    };
    r.unwrap_or_else(|e| rerror(tag, e))
}
