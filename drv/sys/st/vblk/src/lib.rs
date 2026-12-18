// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-virtio-blk.sys: the first virtio block device, published as
//! \srv\blk0: a root holding data, the whole disk. Reads and writes start
//! on a sector; a read's count is cut to whole sectors, a write's must be.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod virtio;

use alloc::collections::BTreeMap;
use alloc::format;

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_INVALID_ARG, DOS_ERR_NOT_FOUND, DOS_ERR_UNSUPPORTED, DosStatus};
use base_proto::{
    OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read,
};
use sdk_kdrv::{Driver, Host, export_kdrv};

use virtio::{Blk, CHUNK, SECTOR};

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const DATA: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

struct Blk0 {
    dev: Blk,
    // fid -> at data
    fids: BTreeMap<u32, bool>,
}

impl Blk0 {
    fn get(&self, fid: u32) -> Result<bool, DosStatus> {
        self.fids.get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
    }

    fn size(&self) -> u64 {
        self.dev.sectors * SECTOR as u64
    }

    fn entry(&self, data: bool) -> Stat {
        if !data {
            return Stat::new(ROOT, STAT_READ, 0, 0);
        }
        let mode = if self.dev.ro { STAT_READ } else { STAT_READ | STAT_WRITE };
        let mut s = Stat::new(DATA, mode, self.size(), 0);
        let _ = s.set_name("data");
        s
    }

    // The sector at offset and how many bytes of len fit before the end.
    fn span(&self, offset: u64, len: usize) -> Result<(u64, usize), DosStatus> {
        if offset % SECTOR as u64 != 0 || len < SECTOR {
            return Err(DOS_ERR_INVALID_ARG);
        }
        let left = self.size().saturating_sub(offset);
        Ok((offset / SECTOR as u64, (len as u64).min(left) as usize / SECTOR * SECTOR))
    }
}

impl Driver for Blk0 {
    const NAME: &'static str = "sys-virtio-blk";

    // cfg: transport=auto or transport=pci; MMIO comes with aarch64.
    fn init(host: Host, cfg: &[u8]) -> Result<Blk0, DosStatus> {
        if !matches!(cfg, b"" | b"transport=auto" | b"transport=pci") {
            return Err(DOS_ERR_UNSUPPORTED);
        }
        let dev = Blk::open(host)?;
        host.publish("blk0")?;
        host.log(&format!("blk0: {} sectors{}", dev.sectors, if dev.ro { ", read-only" } else { "" }));
        Ok(Blk0 { dev, fids: BTreeMap::new() })
    }
}

impl Server for Blk0 {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.insert(fid, false);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
        let mut data = self.get(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if data || *n != "data" {
                break;
            }
            data = true;
            w.wqid[w.nwqid as usize] = DATA;
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, data);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), DosStatus> {
        let data = self.get(fid)?;
        if mode & 3 != OREAD && (!data || self.dev.ro) {
            return Err(DOS_ERR_ACCESS);
        }
        Ok((if data { DATA } else { ROOT }, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if !self.get(fid)? {
            return dir_read(&[self.entry(true)], offset, out);
        }
        let (mut sector, len) = self.span(offset, out.len())?;
        for o in out[..len].chunks_mut(CHUNK) {
            self.dev.io(false, sector, o.len())?;
            o.copy_from_slice(&self.dev.data()[..o.len()]);
            sector += (o.len() / SECTOR) as u64;
        }
        Ok(len)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, DosStatus> {
        if !self.get(fid)? || self.dev.ro {
            return Err(DOS_ERR_ACCESS);
        }
        if data.len() % SECTOR != 0 {
            return Err(DOS_ERR_INVALID_ARG);
        }
        let (mut sector, len) = self.span(offset, data.len())?;
        for d in data[..len].chunks(CHUNK) {
            self.dev.data()[..d.len()].copy_from_slice(d);
            self.dev.io(true, sector, d.len())?;
            sector += (d.len() / SECTOR) as u64;
        }
        Ok(len)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        *out = self.entry(self.get(fid)?);
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid);
        Err(DOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

export_kdrv!(Blk0);
