// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \proc\: a directory per live process, holding
//!   status  `<pid> <ppid> <name> <running|exiting> <threads>`
//!   mem     `<bytes of address space claimed> <bytes of it mapped>`
//!   ctl     takes `kill`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_proto::{
    PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read, serve,
};
use mtoskrnl_ke_ts::Mutex;
use mtoskrnl_msg::{ChannelId, Endpoint};
use mtoskrnl_ps::{self as ps, Process};

const FILES: [&str; 3] = ["status", "mem", "ctl"];
const CTL: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Dir(u64),
    // A process and an index into FILES.
    File(u64, usize),
}

impl Node {
    fn qid(self) -> Qid {
        match self {
            Node::Root => Qid { kind: QID_DIR, version: 0, path: 0 },
            Node::Dir(pid) => Qid { kind: QID_DIR, version: 0, path: (pid + 1) << 2 },
            Node::File(pid, i) => Qid { kind: QID_FILE, version: 0, path: (pid + 1) << 2 | (i as u64 + 1) },
        }
    }

    fn stat(self, name: &str) -> Stat {
        let mode = match self {
            Node::File(_, CTL) => STAT_WRITE,
            _ => STAT_READ,
        };
        let mut s = Stat::new(self.qid(), mode, 0, 0);
        let _ = s.set_name(name);
        s
    }
}

fn status(p: &Process) -> String {
    let state = if p.exiting() { "exiting" } else { "running" };
    format!("{} {} {} {} {}\n", p.pid, p.ppid, p.name, state, p.threads())
}

fn mem(p: &Process) -> String {
    let (all, mapped) = p.usage();
    format!("{all} {mapped}\n")
}

fn live(pid: u64) -> Result<Arc<Process>, MtStatus> {
    ps::process(pid).ok_or(MTOS_ERR_NOT_FOUND)
}

pub struct Proc {
    // Rank 15, but only held inside a call: the process registry (11) and
    // address spaces (40) are read without it.
    fids: Mutex<BTreeMap<u32, Node>>,
}

static PROC: Proc = Proc::new();

/// The endpoint for \proc\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&PROC)
}

impl Proc {
    pub const fn new() -> Proc {
        Proc { fids: Mutex::new(15, BTreeMap::new()) }
    }

    fn fid(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.lock().get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }
}

impl Default for Proc {
    fn default() -> Proc {
        Proc::new()
    }
}

impl Endpoint for Proc {
    fn request(&self, _: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        Some(serve(&mut &*self, ctx, req))
    }
}

impl Server for &Proc {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.lock().insert(fid, Node::Root);
        Ok(Node::Root.qid())
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut at = self.fid(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            let next = match at {
                Node::Root => n.parse().ok().filter(|&pid| ps::process(pid).is_some()).map(Node::Dir),
                Node::Dir(pid) => FILES.iter().position(|f| f == n).map(|i| Node::File(pid, i)),
                Node::File(..) => None,
            };
            let Some(next) = next else {
                break;
            };
            at = next;
            w.wqid[w.nwqid as usize] = at.qid();
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.lock().insert(new_fid, at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        let n = self.fid(fid)?;
        if let Node::Dir(pid) | Node::File(pid, _) = n {
            live(pid)?;
        }
        Ok((n.qid(), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let text = match self.fid(fid)? {
            Node::Root => {
                let v: Vec<Stat> = ps::processes().iter().map(|p| Node::Dir(p.pid).stat(&format!("{}", p.pid))).collect();
                return dir_read(&v, offset, out);
            }
            Node::Dir(pid) => {
                live(pid)?;
                let v: Vec<Stat> = FILES.iter().enumerate().map(|(i, f)| Node::File(pid, i).stat(f)).collect();
                return dir_read(&v, offset, out);
            }
            Node::File(pid, 0) => status(&*live(pid)?),
            Node::File(pid, 1) => mem(&*live(pid)?),
            Node::File(..) => String::new(),
        };
        let b = &text.as_bytes()[(offset.min(text.len() as u64) as usize)..];
        let n = b.len().min(out.len());
        out[..n].copy_from_slice(&b[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let pid = match self.fid(fid)? {
            Node::File(pid, CTL) => pid,
            Node::File(..) => return Err(MTOS_ERR_ACCESS),
            _ => return Err(MTOS_ERR_IS_DIR),
        };
        let p = live(pid)?;
        match core::str::from_utf8(data).map(str::trim) {
            Ok("kill") => ps::kill(&p, -1),
            Ok("suspend") => return Err(MTOS_ERR_UNSUPPORTED),
            _ => return Err(MTOS_ERR_INVALID_ARG),
        }
        Ok(data.len())
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = match self.fid(fid)? {
            Node::Root => Node::Root.stat(""),
            Node::Dir(pid) => Node::Dir(pid).stat(&format!("{pid}")),
            Node::File(pid, i) => {
                let p = live(pid)?;
                let mut s = Node::File(pid, i).stat(FILES[i]);
                s.size = match i {
                    0 => status(&p).len() as u64,
                    1 => mem(&p).len() as u64,
                    _ => 0,
                };
                s
            }
        };
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.lock().remove(&fid);
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.lock().remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}
