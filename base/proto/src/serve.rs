// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One T-message through a Server: what every server loop does with a
//! request, in the kernel, in a sys-*.sys and in a udrv-*.exe.

use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUFFER_TOO_SMALL, MTOS_ERR_NOT_FOUND, MtStatus};

use crate::{HEADER_LEN, IOHDR, MAX_MSIZE, Msg, NO_TAG, ReqCtx, Server, Stat, decode, encode};

/// m encoded with tag, in a buffer of its size.
pub fn encode_vec(tag: u16, m: &Msg) -> Result<Vec<u8>, MtStatus> {
    let mut buf = vec![0; 512];
    let n = match encode(tag, m, &mut buf) {
        Err(MTOS_ERR_BUFFER_TOO_SMALL) => {
            buf = vec![0; MAX_MSIZE as usize];
            encode(tag, m, &mut buf)?
        }
        r => r?,
    };
    buf.truncate(n);
    Ok(buf)
}

pub fn rerror(tag: u16, status: MtStatus) -> Vec<u8> {
    encode_vec(tag, &Msg::Rerror { status, diag: "" }).unwrap_or_default()
}

/// Decodes req, calls s, and encodes its reply.
pub fn serve(s: &mut dyn Server, ctx: ReqCtx, req: &[u8]) -> Vec<u8> {
    let (h, m) = match decode(req, MAX_MSIZE) {
        Ok(x) => x,
        Err(e) => {
            let tag = if req.len() >= HEADER_LEN { u16::from_le_bytes([req[5], req[6]]) } else { NO_TAG };
            return rerror(tag, e);
        }
    };
    let tag = h.tag;
    let enc = |m: &Msg| encode_vec(tag, m);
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
