// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \vol\: an empty file per drive letter the asking client has mounted
//! (20A), so `dir \vol\` shows C.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_NOT_FOUND, DosStatus};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use doskrnl_ke_ts::Mutex;
use doskrnl_msg::{ChannelId, Endpoint, serve};

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };

pub struct Vol {
    // Fid -> the drive letter it is on; None for the root. Rank 15, but
    // only held inside a call: the mount tables (12) are read without it.
    fids: Mutex<BTreeMap<u32, Option<u8>>>,
}

static VOL: Vol = Vol::new();

/// The endpoint for \vol\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&VOL)
}

fn qid(d: u8) -> Qid {
    Qid { kind: QID_FILE, version: 0, path: d as u64 }
}

fn stat(d: u8) -> Stat {
    let mut s = Stat::new(qid(d), STAT_READ, 0, 0);
    let _ = s.set_name(core::str::from_utf8(&[d]).unwrap_or(""));
    s
}

impl Vol {
    pub const fn new() -> Vol {
        Vol { fids: Mutex::new(15, BTreeMap::new()) }
    }

    fn fid(&self, fid: u32) -> Result<Option<u8>, DosStatus> {
        self.fids.lock().get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
    }
}

impl Default for Vol {
    fn default() -> Vol {
        Vol::new()
    }
}

impl Endpoint for Vol {
    fn request(&self, _: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        Some(serve(&mut &*self, ctx, req))
    }
}

impl Server for &Vol {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.lock().insert(fid, None);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, ctx: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
        let mut at = self.fid(fid)?;
        let drives = doskrnl_ns::drives(ctx.client);
        let mut w = WalkResult::default();
        for n in wnames {
            let d = match n.as_bytes() {
                &[d] => d.to_ascii_uppercase(),
                _ => break,
            };
            if at.is_some() || !drives.contains(&d) {
                break;
            }
            at = Some(d);
            w.wqid[w.nwqid as usize] = qid(d);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.lock().insert(new_fid, at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), DosStatus> {
        Ok((self.fid(fid)?.map_or(ROOT, qid), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, ctx: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if self.fid(fid)?.is_some() {
            return Ok(0);
        }
        let v: Vec<Stat> = doskrnl_ns::drives(ctx.client).into_iter().map(stat).collect();
        dir_read(&v, offset, out)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        *out = self.fid(fid)?.map_or(Stat::new(ROOT, STAT_READ, 0, 0), stat);
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.lock().remove(&fid);
        Err(DOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.lock().remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

#[cfg(test)]
mod tests;
