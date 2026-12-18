// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs a synchronous base-proto Server as a channel endpoint.

use alloc::vec;
use alloc::vec::Vec;

use base_abi::{DOS_ERR_BAD_FORMAT, DOS_ERR_NOT_FOUND, DosStatus};
use base_proto::{HEADER_LEN, IOHDR, MAX_MSIZE, Msg, NO_TAG, ReqCtx, Server, Stat, decode};
use doskrnl_ke_ts::Mutex;

use crate::{ChannelId, Endpoint, encode_vec, rerror};

/// A built-in server behind a channel. Its state lock has rank 15: it may
/// call into msg (20) but not take process or namespace locks.
pub struct Served<S>(Mutex<S>);

impl<S> Served<S> {
    pub const fn new(s: S) -> Served<S> {
        Served(Mutex::new(15, s))
    }
}

impl<S: Server + Send> Endpoint for Served<S> {
    fn request(&self, _chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        Some(serve(&mut *self.0.lock(), ctx, req))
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
    let r: Result<Vec<u8>, DosStatus> = match m {
        Msg::Tversion { msize, version } => {
            s.version(ctx, msize, version).and_then(|(msize, version)| enc(&Msg::Rversion { msize, version }))
        }
        Msg::Tattach { fid, args } => s.attach(ctx, fid, args).and_then(|qid| enc(&Msg::Rattach { qid })),
        Msg::Tflush { old_tag } => s.flush(ctx, old_tag).and_then(|_| enc(&Msg::Rflush)),
        Msg::Twalk { fid, new_fid, nwname, wname } => {
            let names = &wname[..nwname as usize];
            match s.walk(ctx, fid, new_fid, names) {
                Ok(w) if !names.is_empty() && w.nwqid == 0 => Err(DOS_ERR_NOT_FOUND),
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
        _ => Err(DOS_ERR_BAD_FORMAT),
    };
    r.unwrap_or_else(|e| rerror(tag, e))
}
