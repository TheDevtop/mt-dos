// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A NIC as \srv\ether<n>, which the kernel attaches to \net\: a root
//! holding data, where a read gives one received frame (or, with none
//! within a few ms, MTOS_ERR_TIMEOUT, so writes get their turn in the one
//! request loop) and a write sends one, and addr, the MAC as 12 hex
//! digits. Frames are Ethernet without the FCS.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{
    OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read,
};

/// The longest frame, header included, FCS not.
pub const MTU: usize = 1514;

/// What a NIC driver gives.
pub trait Nic {
    fn mac(&self) -> [u8; 6];
    /// A frame into out, or MTOS_ERR_TIMEOUT if none comes within a few ms.
    fn recv(&mut self, out: &mut [u8]) -> Result<usize, MtStatus>;
    fn send(&mut self, frame: &[u8]) -> Result<(), MtStatus>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Data,
    Addr,
}

const FILES: [(&str, Node); 2] = [("addr", Node::Addr), ("data", Node::Data)];

fn qid(n: Node) -> Qid {
    match n {
        Node::Root => Qid { kind: QID_DIR, version: 0, path: 0 },
        Node::Data => Qid { kind: QID_FILE, version: 0, path: 1 },
        Node::Addr => Qid { kind: QID_FILE, version: 0, path: 2 },
    }
}

struct Ether<'a> {
    nic: &'a mut dyn Nic,
    addr: String,
    fids: BTreeMap<u32, Node>,
}

/// Posts \srv\<name> and serves nic through it until the pipe ends.
pub fn serve(name: &str, nic: &mut dyn Nic) -> Result<(), MtStatus> {
    let addr = nic.mac().iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n";
    crate::serve(name, &mut Ether { nic, addr, fids: BTreeMap::new() })
}

impl Ether<'_> {
    fn get(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn entry(&self, n: Node) -> Stat {
        let (mode, size, name) = match n {
            Node::Root => return Stat::new(qid(n), STAT_READ, 0, 0),
            Node::Data => (STAT_READ | STAT_WRITE, 0, "data"),
            Node::Addr => (STAT_READ, self.addr.len() as u64, "addr"),
        };
        let mut s = Stat::new(qid(n), mode, size, 0);
        let _ = s.set_name(name);
        s
    }
}

impl Server for Ether<'_> {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, Node::Root);
        Ok(qid(Node::Root))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut n = self.get(fid)?;
        let mut w = WalkResult::default();
        for wn in wnames {
            let Some(&(_, next)) = FILES.iter().find(|(f, _)| n == Node::Root && f == wn) else {
                break;
            };
            n = next;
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
            Node::Root => dir_read(&[self.entry(Node::Addr), self.entry(Node::Data)], offset, out),
            Node::Data => self.nic.recv(out),
            Node::Addr => {
                let b = self.addr.as_bytes();
                let at = offset.min(b.len() as u64) as usize;
                let k = out.len().min(b.len() - at);
                out[..k].copy_from_slice(&b[at..at + k]);
                Ok(k)
            }
        }
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        match self.get(fid)? {
            Node::Root => Err(MTOS_ERR_IS_DIR),
            Node::Addr => Err(MTOS_ERR_ACCESS),
            Node::Data if data.len() < 14 || data.len() > MTU => Err(MTOS_ERR_INVALID_ARG),
            Node::Data => self.nic.send(data).map(|_| data.len()),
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
