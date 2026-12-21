// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \dev\kdrv\, mounted there by mtoskrnl-ex:
//!   ctl            reads `<id> <name> <state>` per driver; takes
//!                  `unload <id>` and `unload <id> force`
//!   <name>.<id>\stats
//!                  `<id> <state> <inflight> <fids> <pool> <mmio> <dma>`

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{
    PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read, serve,
};
use mtoskrnl_ke_ts::Mutex;
use mtoskrnl_msg::{ChannelId, Endpoint};

use crate::{Driver, drivers, unload};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Ctl,
    Dir(u32),
    Stats(u32),
}

impl Node {
    fn qid(self) -> Qid {
        match self {
            Node::Root => Qid { kind: QID_DIR, version: 0, path: 0 },
            Node::Ctl => Qid { kind: QID_FILE, version: 0, path: 1 },
            Node::Dir(id) => Qid { kind: QID_DIR, version: 0, path: (id as u64) << 2 | 2 },
            Node::Stats(id) => Qid { kind: QID_FILE, version: 0, path: (id as u64) << 2 | 3 },
        }
    }

    fn stat(self, name: &str) -> Stat {
        let mode = if self == Node::Ctl { STAT_READ | STAT_WRITE } else { STAT_READ };
        let mut s = Stat::new(self.qid(), mode, 0, 0);
        let _ = s.set_name(name);
        s
    }
}

// A driver may be loaded more than once: its id tells them apart.
fn dir(d: &Driver) -> String {
    format!("{}.{}", d.name, d.id)
}

fn driver(id: u32) -> Result<Arc<Driver>, MtStatus> {
    drivers().into_iter().find(|d| d.id == id).ok_or(MTOS_ERR_NOT_FOUND)
}

fn text(s: &str, offset: u64, out: &mut [u8]) -> usize {
    let b = &s.as_bytes()[(offset.min(s.len() as u64) as usize)..];
    let n = b.len().min(out.len());
    out[..n].copy_from_slice(&b[..n]);
    n
}

pub struct Kdrv {
    // Rank 15, held only inside a call: unload runs without it.
    fids: Mutex<BTreeMap<u32, Node>>,
}

static KDRV: Kdrv = Kdrv { fids: Mutex::new(15, BTreeMap::new()) };

/// The endpoint for \dev\kdrv\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&KDRV)
}

impl Kdrv {
    fn fid(&self, fid: u32) -> Result<Node, MtStatus> {
        self.fids.lock().get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }
}

impl Endpoint for Kdrv {
    fn request(&self, _: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        Some(serve(&mut &*self, ctx, req))
    }
}

impl Server for &Kdrv {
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
                Node::Root if *n == "ctl" => Some(Node::Ctl),
                Node::Root => drivers().into_iter().find(|d| dir(d) == *n).map(|d| Node::Dir(d.id)),
                Node::Dir(id) if *n == "stats" => Some(Node::Stats(id)),
                _ => None,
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
        if let Node::Dir(id) | Node::Stats(id) = n {
            driver(id)?;
        }
        Ok((n.qid(), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let s = match self.fid(fid)? {
            Node::Root => {
                let mut v = Vec::from([Node::Ctl.stat("ctl")]);
                v.extend(drivers().iter().map(|d| Node::Dir(d.id).stat(&dir(d))));
                return dir_read(&v, offset, out);
            }
            Node::Dir(id) => return dir_read(&[Node::Stats(id).stat("stats")], offset, out),
            Node::Ctl => drivers().iter().map(|d| format!("{} {} {}\n", d.id, d.name, d.state_name())).collect::<String>(),
            Node::Stats(id) => driver(id)?.stats(),
        };
        Ok(text(&s, offset, out))
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        match self.fid(fid)? {
            Node::Ctl => {}
            Node::Root | Node::Dir(_) => return Err(MTOS_ERR_IS_DIR),
            Node::Stats(_) => return Err(MTOS_ERR_ACCESS),
        }
        let cmd = core::str::from_utf8(data).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let mut w = cmd.split_whitespace();
        let (Some("unload"), Some(id)) = (w.next(), w.next()) else {
            return Err(MTOS_ERR_INVALID_ARG);
        };
        let id = id.parse().map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let force = match w.next() {
            None => false,
            Some("force") => true,
            Some(_) => return Err(MTOS_ERR_INVALID_ARG),
        };
        unload(id, force)?;
        Ok(data.len())
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = match self.fid(fid)? {
            Node::Root => Node::Root.stat(""),
            Node::Ctl => Node::Ctl.stat("ctl"),
            Node::Dir(id) => Node::Dir(id).stat(&dir(&*driver(id)?)),
            Node::Stats(id) => Node::Stats(id).stat("stats"),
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
