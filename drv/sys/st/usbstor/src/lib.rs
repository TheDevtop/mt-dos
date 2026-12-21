// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-usbstor.sys: a USB mass storage disk (Bulk-Only Transport, SCSI,
//! LUN 0), a client of sys-xhci, published like sys-virtio-blk: a root
//! holding data, the whole disk, and bsize, its block size. Reads and
//! writes start on a block; a read's count is cut to whole blocks, a
//! write's must be. cfg: usb=<srv>;srv=<name>;dev=auto|<slot>, by default
//! usb0, blk0 and the first disk. The disk is found at the first Tattach.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod bot;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{
    OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read,
};
use sdk_kdrv::{Driver, Host, export_kdrv};

use bot::{CHUNK, Disk};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Data,
    Bsize,
}

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const DATA: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };
const BSIZE: Qid = Qid { kind: QID_FILE, version: 0, path: 2 };

fn qid(n: Node) -> Qid {
    match n {
        Node::Root => ROOT,
        Node::Data => DATA,
        Node::Bsize => BSIZE,
    }
}

struct Stor {
    host: Host,
    srv: String,
    usb: u64,
    dev: Option<u8>,
    disk: Option<Disk>,
    fids: BTreeMap<u32, Node>,
}

impl Stor {
    fn get(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn disk(&mut self) -> Result<&mut Disk, MtStatus> {
        self.disk.as_mut().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn bsize(&self) -> String {
        format!("{}\n", self.disk.as_ref().map_or(0, |d| d.bsize))
    }

    fn entry(&self, n: Node) -> Stat {
        let (ro, size) = self.disk.as_ref().map_or((true, 0), |d| (d.ro, d.blocks * d.bsize as u64));
        let (mode, size, name) = match n {
            Node::Root => return Stat::new(ROOT, STAT_READ, 0, 0),
            Node::Data if ro => (STAT_READ, size, "data"),
            Node::Data => (STAT_READ | STAT_WRITE, size, "data"),
            Node::Bsize => (STAT_READ, self.bsize().len() as u64, "bsize"),
        };
        let mut s = Stat::new(qid(n), mode, size, 0);
        let _ = s.set_name(name);
        s
    }

    // The block at offset and how many bytes of len, in whole blocks, fit
    // before the end.
    fn span(&mut self, offset: u64, len: usize) -> Result<(u64, usize), MtStatus> {
        let d = self.disk()?;
        let bs = d.bsize as u64;
        if offset % bs != 0 || (len as u64) < bs {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let left = (d.blocks * bs).saturating_sub(offset);
        Ok((offset / bs, ((len as u64).min(left) / bs * bs) as usize))
    }
}

impl Driver for Stor {
    const NAME: &'static str = "sys-usbstor";

    fn init(host: Host, cfg: &[u8]) -> Result<Stor, MtStatus> {
        let cfg = core::str::from_utf8(cfg).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let (mut usb, mut srv, mut dev) = ("usb0", "blk0", None);
        for kv in cfg.split(';').filter(|s| !s.is_empty()) {
            match kv.split_once('=') {
                Some(("usb", v)) => usb = v,
                Some(("srv", v)) => srv = v,
                Some(("dev", "auto")) => dev = None,
                Some(("dev", v)) => dev = Some(v.parse::<u8>().ok().filter(|&n| n > 0).ok_or(MTOS_ERR_INVALID_ARG)?),
                _ => return Err(MTOS_ERR_INVALID_ARG),
            }
        }
        let usb = host.open(usb)?;
        host.publish(srv)?;
        Ok(Stor { host, srv: srv.into(), usb, dev, disk: None, fids: BTreeMap::new() })
    }
}

impl Server for Stor {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        if self.disk.is_none() {
            let d = Disk::open(self.host, self.usb, self.dev)?;
            self.host.log(&format!(
                "{}: slot {}: {} blocks of {}{}",
                self.srv,
                d.slot,
                d.blocks,
                d.bsize,
                if d.ro { ", read-only" } else { "" }
            ));
            self.disk = Some(d);
        }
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
        if mode & 3 != OREAD && (n != Node::Data || self.disk()?.ro) {
            return Err(MTOS_ERR_ACCESS);
        }
        Ok((qid(n), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        match self.get(fid)? {
            Node::Root => dir_read(&[self.entry(Node::Data), self.entry(Node::Bsize)], offset, out),
            Node::Bsize => {
                let b = self.bsize();
                let at = offset.min(b.len() as u64) as usize;
                let k = out.len().min(b.len() - at);
                out[..k].copy_from_slice(&b.as_bytes()[at..at + k]);
                Ok(k)
            }
            Node::Data => {
                let (mut lba, len) = self.span(offset, out.len())?;
                let d = self.disk()?;
                for o in out[..len].chunks_mut(CHUNK / d.bsize * d.bsize) {
                    d.read(lba, o)?;
                    lba += (o.len() / d.bsize) as u64;
                }
                Ok(len)
            }
        }
    }
    fn write(&mut self, _: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        if self.get(fid)? != Node::Data || self.disk()?.ro {
            return Err(MTOS_ERR_ACCESS);
        }
        if data.len() % self.disk()?.bsize != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let (mut lba, len) = self.span(offset, data.len())?;
        let d = self.disk()?;
        for c in data[..len].chunks(CHUNK / d.bsize * d.bsize) {
            d.write(lba, c)?;
            lba += (c.len() / d.bsize) as u64;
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

export_kdrv!(Stor);
