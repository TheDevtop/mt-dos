// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-xhci.sys: the first xHCI controller on PCI and the USB devices on
//! it, hubs included, found once at load, as \srv\usb0: a directory per
//! device, named by its slot, holding desc (its device descriptor, then
//! all of its first configuration's, which is set), ep0 (a write is a
//! setup packet and any OUT data, done at once; a read then gives what an
//! IN request got) and a file per bulk or interrupt endpoint, ep<n>in or
//! ep<n>out, where a read or write is one transfer of at most 64 KiB. A
//! stall is MTOS_ERR_BROKEN_PIPE, the controller's side of the endpoint
//! already reset; an interrupt IN read with no data within a few ms is
//! MTOS_ERR_TIMEOUT, its transfer kept queued for the next read.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod usb;
mod xhci;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_proto::{
    OREAD, OWRITE, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult,
    dir_read,
};
use sdk_kdrv::{Driver, Host, export_kdrv};

use xhci::Xhci;

// Standard requests the controller makes itself.
const SET_ADDRESS: u8 = 5;
const SET_CONFIGURATION: u8 = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Dev(u8),
    Desc(u8),
    Ep0(u8),
    Ep(u8, u8),
}

struct Usb0 {
    x: Xhci,
    // fid -> where it is, and on ep0 what the last IN request got.
    fids: BTreeMap<u32, (Node, Vec<u8>)>,
}

fn qid(n: Node) -> Qid {
    let (kind, path) = match n {
        Node::Root => (QID_DIR, 0),
        Node::Dev(s) => (QID_DIR, (s as u64) << 16),
        Node::Desc(s) => (QID_FILE, (s as u64) << 16 | 1),
        Node::Ep0(s) => (QID_FILE, (s as u64) << 16 | 2),
        Node::Ep(s, a) => (QID_FILE, (s as u64) << 16 | 0x100 | a as u64),
    };
    Qid { kind, version: 0, path }
}

fn name(n: Node) -> String {
    match n {
        Node::Root => String::new(),
        Node::Dev(s) => s.to_string(),
        Node::Desc(_) => "desc".into(),
        Node::Ep0(_) => "ep0".into(),
        Node::Ep(_, a) => format!("ep{}{}", a & 0xF, if a & 0x80 != 0 { "in" } else { "out" }),
    }
}

impl Usb0 {
    fn get(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.get(&fid).map(|f| f.0).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn entry(&self, n: Node) -> Stat {
        let (mode, size) = match n {
            Node::Root | Node::Dev(_) => (STAT_READ, 0),
            Node::Desc(s) => (STAT_READ, self.x.dev(s).map_or(0, |d| d.desc.len() as u64)),
            Node::Ep0(_) => (STAT_READ | STAT_WRITE, 0),
            Node::Ep(_, a) => (if a & 0x80 != 0 { STAT_READ } else { STAT_WRITE }, 0),
        };
        let mut s = Stat::new(qid(n), mode, size, 0);
        let _ = s.set_name(&name(n));
        s
    }

    // What directory n holds.
    fn children(&self, n: Node) -> Vec<Node> {
        match n {
            Node::Root => self.x.devs.iter().map(|d| Node::Dev(d.slot)).collect(),
            Node::Dev(s) => {
                let mut v = vec![Node::Desc(s), Node::Ep0(s)];
                if let Some(d) = self.x.dev(s) {
                    v.extend(d.eps.iter().map(|e| Node::Ep(s, e.addr)));
                }
                v
            }
            _ => Vec::new(),
        }
    }
}

impl Driver for Usb0 {
    const NAME: &'static str = "sys-xhci";

    fn init(host: Host, cfg: &[u8]) -> Result<Usb0, MtStatus> {
        if !cfg.is_empty() {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let mut x = Xhci::open(host)?;
        usb::enumerate(&mut x);
        host.publish("usb0")?;
        host.log(&format!("usb0: {} devices", x.devs.len()));
        Ok(Usb0 { x, fids: BTreeMap::new() })
    }
}

impl Server for Usb0 {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, (Node::Root, Vec::new()));
        Ok(qid(Node::Root))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut n = self.get(fid)?;
        let mut w = WalkResult::default();
        for wn in wnames {
            let Some(c) = self.children(n).into_iter().find(|c| name(*c) == *wn) else {
                break;
            };
            n = c;
            w.wqid[w.nwqid as usize] = qid(n);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, (n, Vec::new()));
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let n = self.get(fid)?;
        let ok = match n {
            Node::Ep0(_) => true,
            Node::Ep(_, a) if a & 0x80 == 0 => mode & 3 == OWRITE,
            _ => mode & 3 == OREAD,
        };
        if !ok {
            return Err(MTOS_ERR_ACCESS);
        }
        Ok((qid(n), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let n = self.get(fid)?;
        match n {
            Node::Root | Node::Dev(_) => {
                let e: Vec<Stat> = self.children(n).into_iter().map(|c| self.entry(c)).collect();
                dir_read(&e, offset, out)
            }
            Node::Desc(s) => {
                let d = &self.x.dev(s).ok_or(MTOS_ERR_NOT_FOUND)?.desc;
                let at = offset.min(d.len() as u64) as usize;
                let k = out.len().min(d.len() - at);
                out[..k].copy_from_slice(&d[at..at + k]);
                Ok(k)
            }
            Node::Ep0(_) => {
                let got = self.fids.get_mut(&fid).map(|f| core::mem::take(&mut f.1)).unwrap_or_default();
                let k = out.len().min(got.len());
                out[..k].copy_from_slice(&got[..k]);
                Ok(k)
            }
            Node::Ep(s, a) if a & 0x80 != 0 => self.x.read(s, a, out),
            Node::Ep(..) => Err(MTOS_ERR_ACCESS),
        }
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        match self.get(fid)? {
            Node::Ep0(s) => {
                if data.len() < 8 {
                    return Err(MTOS_ERR_INVALID_ARG);
                }
                let mut setup = [0u8; 8];
                setup.copy_from_slice(&data[..8]);
                if setup[0] & 0x60 == 0 && matches!(setup[1], SET_ADDRESS | SET_CONFIGURATION) {
                    return Err(MTOS_ERR_ACCESS);
                }
                let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
                let got = if setup[0] & 0x80 != 0 {
                    let mut b = vec![0u8; len];
                    let k = self.x.control(s, setup, &mut b)?;
                    b.truncate(k);
                    b
                } else {
                    if data.len() - 8 != len {
                        return Err(MTOS_ERR_INVALID_ARG);
                    }
                    self.x.control(s, setup, &mut data[8..].to_vec())?;
                    Vec::new()
                };
                if let Some(f) = self.fids.get_mut(&fid) {
                    f.1 = got;
                }
                Ok(data.len())
            }
            Node::Ep(s, a) if a & 0x80 == 0 => self.x.write(s, a, data),
            _ => Err(MTOS_ERR_ACCESS),
        }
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

export_kdrv!(Usb0);
