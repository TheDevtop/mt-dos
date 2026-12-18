// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \srv\: published channels by name, from sys-*.sys drivers and from
//! Ring 3 servers' posted pipes (15A). A fid on a name is what DosMount
//! takes; removing the name delists it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_EXISTS, DOS_ERR_INVALID_ARG, DOS_ERR_IS_DIR, DOS_ERR_NOT_FOUND, DosStatus};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read, valid_name};
use doskrnl_msg::{ChannelId, Endpoint, Served};

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };

pub struct Srv {
    names: BTreeMap<String, ChannelId>,
    // Fid -> the name it is on; None for the root.
    fids: BTreeMap<u32, Option<String>>,
}

static SRV: Served<Srv> = Served::new(Srv::new());

/// The endpoint for \srv\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&SRV)
}

/// Publishes chan as \srv\name.
pub fn publish(name: &str, chan: ChannelId) -> Result<(), DosStatus> {
    SRV.with(|s| s.publish(name, chan))
}

/// The channel published as \srv\name.
pub fn lookup(name: &str) -> Option<ChannelId> {
    SRV.with(|s| s.names.get(name).copied())
}

/// Takes \srv\name away; fids on it find nothing from now on.
pub fn delist(name: &str) {
    SRV.with(|s| s.names.remove(name));
}

/// The channel published under the name sfid is on.
pub fn channel(sfid: u32) -> Result<ChannelId, DosStatus> {
    SRV.with(|s| s.channel(sfid))
}

// A channel is published once, so its id names the file.
fn qid(c: ChannelId) -> Qid {
    Qid { kind: QID_FILE, version: 0, path: c.0 }
}

fn stat(name: &str, c: ChannelId) -> Stat {
    let mut s = Stat::new(qid(c), STAT_READ, 0, 0);
    let _ = s.set_name(name);
    s
}

impl Srv {
    pub const fn new() -> Srv {
        Srv { names: BTreeMap::new(), fids: BTreeMap::new() }
    }

    pub fn publish(&mut self, name: &str, chan: ChannelId) -> Result<(), DosStatus> {
        if !valid_name(name) || Stat::unset().set_name(name).is_err() {
            return Err(DOS_ERR_INVALID_ARG);
        }
        if self.names.contains_key(name) {
            return Err(DOS_ERR_EXISTS);
        }
        self.names.insert(name.to_string(), chan);
        Ok(())
    }

    pub fn channel(&self, sfid: u32) -> Result<ChannelId, DosStatus> {
        match self.fids.get(&sfid) {
            Some(Some(n)) => self.names.get(n).copied().ok_or(DOS_ERR_NOT_FOUND),
            Some(None) => Err(DOS_ERR_IS_DIR),
            None => Err(DOS_ERR_NOT_FOUND),
        }
    }

    fn fid(&self, fid: u32) -> Result<&Option<String>, DosStatus> {
        self.fids.get(&fid).ok_or(DOS_ERR_NOT_FOUND)
    }
}

impl Default for Srv {
    fn default() -> Srv {
        Srv::new()
    }
}

impl Server for Srv {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.insert(fid, None);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
        let mut at = self.fid(fid)?.clone();
        let mut w = WalkResult::default();
        for n in wnames {
            let Some(&c) = self.names.get(*n).filter(|_| at.is_none()) else {
                break;
            };
            at = Some(n.to_string());
            w.wqid[w.nwqid as usize] = qid(c);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), DosStatus> {
        match self.fid(fid)? {
            None => Ok((ROOT, 0)),
            Some(n) => Ok((qid(*self.names.get(n).ok_or(DOS_ERR_NOT_FOUND)?), 0)),
        }
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if self.fid(fid)?.is_some() {
            return Ok(0);
        }
        let v: Vec<Stat> = self.names.iter().map(|(n, &c)| stat(n, c)).collect();
        dir_read(&v, offset, out)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        *out = match self.fid(fid)? {
            None => Stat::new(ROOT, STAT_READ, 0, 0),
            Some(n) => stat(n, *self.names.get(n).ok_or(DOS_ERR_NOT_FOUND)?),
        };
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        match self.fids.remove(&fid).ok_or(DOS_ERR_NOT_FOUND)? {
            None => Err(DOS_ERR_ACCESS),
            Some(n) => self.names.remove(&n).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND),
        }
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

#[cfg(test)]
mod tests;
