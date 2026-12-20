// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \env\: environment variables as files, a set per client (20A). A child
//! starts with a copy of its parent's set (fork) and its set goes when it
//! does (free); mtoskrnl-ex calls both from mtoskrnl-ps's ProcessHook.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND,
    MTOS_ERR_UNSUPPORTED, MtStatus,
};
use base_proto::{
    ClientId, OAPPEND, OTRUNC, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat,
    WSTAT_KEEP_MODE, WSTAT_KEEP_MTIME, WSTAT_KEEP_SIZE, WalkResult, dir_read,
};
use mtoskrnl_msg::{Endpoint, Served};

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
pub const VAR_MAX: usize = 64 * 1024;

#[derive(Clone)]
struct Var {
    path: u64,
    data: Vec<u8>,
}

impl Var {
    fn qid(&self) -> Qid {
        Qid { kind: QID_FILE, version: 0, path: self.path }
    }

    fn stat(&self, name: &str) -> Stat {
        let mut s = Stat::new(self.qid(), STAT_READ | STAT_WRITE, self.data.len() as u64, 0);
        let _ = s.set_name(name);
        s
    }
}

type Set = BTreeMap<String, Var>;

pub struct Env {
    sets: BTreeMap<ClientId, Set>,
    // Fid -> its variable (None: the root) and open mode.
    fids: BTreeMap<u32, (Option<String>, u8)>,
    next: u64,
}

static ENV: Served<Env> = Served::new(Env::new());

/// The endpoint for \env\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&ENV)
}

/// Gives child a copy of parent's variables.
pub fn fork(parent: ClientId, child: ClientId) {
    ENV.with(|e| e.fork(parent, child));
}

/// Forgets client's variables.
pub fn free(client: ClientId) {
    ENV.with(|e| e.sets.remove(&client));
}

impl Env {
    pub const fn new() -> Env {
        Env { sets: BTreeMap::new(), fids: BTreeMap::new(), next: 1 }
    }

    pub fn fork(&mut self, parent: ClientId, child: ClientId) {
        let s = self.sets.get(&parent).cloned().unwrap_or_default();
        self.sets.insert(child, s);
    }

    fn set(&mut self, c: ClientId) -> &mut Set {
        self.sets.entry(c).or_default()
    }

    fn fid(&self, fid: u32) -> Result<(Option<String>, u8), MtStatus> {
        self.fids.get(&fid).cloned().ok_or(MTOS_ERR_NOT_FOUND)
    }

    // The variable fid is on, in ctx's set.
    fn var(&mut self, ctx: ReqCtx, fid: u32) -> Result<(&mut Var, u8), MtStatus> {
        let (name, mode) = self.fid(fid)?;
        let name = name.ok_or(MTOS_ERR_IS_DIR)?;
        Ok((self.set(ctx.client).get_mut(&name).ok_or(MTOS_ERR_NOT_FOUND)?, mode))
    }
}

impl Default for Env {
    fn default() -> Env {
        Env::new()
    }
}

fn resize(d: &mut Vec<u8>, n: u64) -> Result<(), MtStatus> {
    if n > VAR_MAX as u64 {
        return Err(MTOS_ERR_NO_MEM);
    }
    d.resize(n as usize, 0);
    Ok(())
}

impl Server for Env {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, (None, 0));
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, ctx: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let (mut at, _) = self.fid(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            let Some(v) = self.set(ctx.client).get(*n).filter(|_| at.is_none()) else {
                break;
            };
            w.wqid[w.nwqid as usize] = v.qid();
            w.nwqid += 1;
            at = Some(n.to_string());
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, (at, 0));
        }
        Ok(w)
    }
    fn open(&mut self, ctx: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let (name, _) = self.fid(fid)?;
        let qid = match name {
            None => ROOT,
            Some(_) => {
                let (v, _) = self.var(ctx, fid)?;
                if mode & OTRUNC != 0 {
                    v.data.clear();
                }
                v.qid()
            }
        };
        self.fids.insert(fid, (name, mode));
        Ok((qid, 0))
    }
    fn create(&mut self, ctx: ReqCtx, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), MtStatus> {
        if self.fid(fid)?.0.is_some() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if kind != QID_FILE {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        Stat::unset().set_name(name)?;
        let path = self.next;
        let set = self.set(ctx.client);
        if set.contains_key(name) {
            return Err(MTOS_ERR_EXISTS);
        }
        let v = Var { path, data: Vec::new() };
        let qid = v.qid();
        set.insert(name.to_string(), v);
        self.next += 1;
        self.fids.insert(fid, (Some(name.to_string()), mode));
        Ok((qid, 0))
    }
    fn read(&mut self, ctx: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if self.fid(fid)?.0.is_none() {
            let v: Vec<Stat> = self.set(ctx.client).iter().map(|(n, v)| v.stat(n)).collect();
            return dir_read(&v, offset, out);
        }
        let (v, _) = self.var(ctx, fid)?;
        let d = &v.data[(offset.min(v.data.len() as u64) as usize)..];
        let n = d.len().min(out.len());
        out[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
    fn write(&mut self, ctx: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let (v, mode) = self.var(ctx, fid)?;
        let at = if mode & OAPPEND != 0 { v.data.len() as u64 } else { offset };
        let end = at.checked_add(data.len() as u64).ok_or(MTOS_ERR_INVALID_ARG)?;
        if end > v.data.len() as u64 {
            resize(&mut v.data, end)?;
        }
        v.data[at as usize..end as usize].copy_from_slice(data);
        Ok(data.len())
    }
    fn stat(&mut self, ctx: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = match self.fid(fid)?.0 {
            None => Stat::new(ROOT, STAT_READ | STAT_WRITE, 0, 0),
            Some(n) => self.var(ctx, fid)?.0.stat(&n),
        };
        Ok(())
    }
    // Only the size changes: truncating or extending with zeros.
    fn wstat(&mut self, ctx: ReqCtx, fid: u32, st: &Stat) -> Result<(), MtStatus> {
        if st.mode != WSTAT_KEEP_MODE || st.mtime_ns != WSTAT_KEEP_MTIME || !st.name().is_empty() {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let (v, _) = self.var(ctx, fid)?;
        if st.size != WSTAT_KEEP_SIZE {
            resize(&mut v.data, st.size)?;
        }
        Ok(())
    }
    fn remove(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        let (name, _) = self.fids.remove(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        let name = name.ok_or(MTOS_ERR_ACCESS)?;
        self.set(ctx.client).remove(&name).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

#[cfg(test)]
mod tests;
