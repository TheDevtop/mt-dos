// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-sd.exe: the SD card in an SD host controller, the Pi 4's EMMC2,
//! published as \srv\<srv> like the other block servers: a root holding
//! data, the whole card, and bsize, its block size (512). Reads and
//! writes start on a sector; a read's count is cut to whole sectors, a
//! write's must be. sm.exe gives it the controller's registers; cfg
//! clock=<hz> names the base clock where the controller does not.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

mod sdhci;

use alloc::collections::BTreeMap;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{
    OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read,
};
use sdk_std::{eprintln, println};
use sdk_udrv::{Device, Mmio};

use sdhci::{CHUNK, SECTOR, Sd};

sdk_std::exe!(main);

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const DATA: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };
const BSIZE: Qid = Qid { kind: QID_FILE, version: 0, path: 2 };
const BSIZE_TEXT: &str = "512\n";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Data,
    Bsize,
}

fn qid(n: Node) -> Qid {
    match n {
        Node::Root => ROOT,
        Node::Data => DATA,
        Node::Bsize => BSIZE,
    }
}

struct Card {
    dev: Sd,
    fids: BTreeMap<u32, Node>,
}

impl Card {
    fn get(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn size(&self) -> u64 {
        self.dev.sectors * SECTOR as u64
    }

    fn entry(&self, n: Node) -> Stat {
        let (mode, size, name) = match n {
            Node::Root => return Stat::new(ROOT, STAT_READ, 0, 0),
            Node::Data => (STAT_READ | STAT_WRITE, self.size(), "data"),
            Node::Bsize => (STAT_READ, BSIZE_TEXT.len() as u64, "bsize"),
        };
        let mut s = Stat::new(qid(n), mode, size, 0);
        let _ = s.set_name(name);
        s
    }

    // The sector at offset and how many bytes of len fit before the end.
    fn span(&self, offset: u64, len: usize) -> Result<(u64, usize), MtStatus> {
        if offset % SECTOR as u64 != 0 || len < SECTOR {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let left = self.size().saturating_sub(offset);
        Ok((offset / SECTOR as u64, (len as u64).min(left) as usize / SECTOR * SECTOR))
    }
}

impl Server for Card {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, Node::Root);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut n = self.get(fid)?;
        let mut w = WalkResult::default();
        for wn in wnames {
            n = match (n, *wn) {
                (Node::Root, "data") => Node::Data,
                (Node::Root, "bsize") => Node::Bsize,
                _ => break,
            };
            w.wqid[w.nwqid as usize] = qid(n);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, n);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let n = self.get(fid)?;
        if mode & 3 != OREAD && n != Node::Data {
            return Err(MTOS_ERR_ACCESS);
        }
        Ok((qid(n), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        match self.get(fid)? {
            Node::Root => return dir_read(&[self.entry(Node::Data), self.entry(Node::Bsize)], offset, out),
            Node::Bsize => {
                let b = BSIZE_TEXT.as_bytes();
                let at = offset.min(b.len() as u64) as usize;
                let k = out.len().min(b.len() - at);
                out[..k].copy_from_slice(&b[at..at + k]);
                return Ok(k);
            }
            Node::Data => {}
        }
        let (mut sector, len) = self.span(offset, out.len())?;
        for o in out[..len].chunks_mut(CHUNK) {
            self.dev.read(sector, o)?;
            sector += (o.len() / SECTOR) as u64;
        }
        Ok(len)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        if self.get(fid)? != Node::Data {
            return Err(MTOS_ERR_ACCESS);
        }
        if data.len() % SECTOR != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let (mut sector, len) = self.span(offset, data.len())?;
        for d in data[..len].chunks(CHUNK) {
            self.dev.write(sector, d)?;
            sector += (d.len() / SECTOR) as u64;
        }
        Ok(len)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = self.entry(self.get(fid)?);
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid);
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

fn open(dev: &Device) -> Result<Sd, MtStatus> {
    let mut clock = 0;
    for c in &dev.cfg {
        match c.split_once('=') {
            Some(("clock", v)) => clock = v.parse().map_err(|_| MTOS_ERR_INVALID_ARG)?,
            _ => return Err(MTOS_ERR_INVALID_ARG),
        }
    }
    let &(pa, len) = dev.reg.first().ok_or(MTOS_ERR_INVALID_ARG)?;
    Sd::open(Mmio::map(pa, len as usize)?, clock)
}

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-sd: bad arguments: error {e}");
            return 1;
        }
    };
    let sd = match open(&dev) {
        Ok(sd) => sd,
        Err(e) => {
            eprintln!("udrv-sd: {}: error {e}", dev.srv);
            return 1;
        }
    };
    println!("udrv-sd: {}: {} sectors", dev.srv, sd.sectors);
    let mut c = Card { dev: sd, fids: BTreeMap::new() };
    match sdk_udrv::serve(&dev.srv, &mut c) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-sd: {}: error {e}", dev.srv);
            1
        }
    }
}
