// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-test.sys: the smallest real driver, for the loader's tests. It
//! publishes \srv\test, a root holding one file, hello.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

use alloc::collections::BTreeMap;

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_NOT_FOUND, DosStatus};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use sdk_kdrv::{Driver, Host, export_kdrv};

const HELLO: &[u8] = b"hello from a driver";
const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const FILE: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

struct Test {
    host: Host,
    // fid -> at the file
    fids: BTreeMap<u32, bool>,
}

impl Test {
    fn get(&self, fid: u32) -> Result<bool, DosStatus> {
        self.fids.get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
    }

    fn stat(file: bool) -> Stat {
        let mut s = Stat::new(if file { FILE } else { ROOT }, STAT_READ, if file { HELLO.len() as u64 } else { 0 }, 0);
        let _ = s.set_name(if file { "hello" } else { "" });
        s
    }
}

impl Driver for Test {
    const NAME: &'static str = "sys-test";

    fn init(host: Host, _: &[u8]) -> Result<Test, DosStatus> {
        host.publish("test")?;
        host.log("hello");
        Ok(Test { host, fids: BTreeMap::new() })
    }

    fn unload(&mut self) -> Result<(), DosStatus> {
        self.host.log("bye");
        Ok(())
    }
}

impl Server for Test {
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
        let mut file = self.get(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if file || *n != "hello" {
                break;
            }
            file = true;
            w.wqid[w.nwqid as usize] = FILE;
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, file);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), DosStatus> {
        Ok((if self.get(fid)? { FILE } else { ROOT }, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if !self.get(fid)? {
            return dir_read(&[Test::stat(true)], offset, out);
        }
        let d = &HELLO[(offset as usize).min(HELLO.len())..];
        let n = d.len().min(out.len());
        out[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        *out = Test::stat(self.get(fid)?);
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

export_kdrv!(Test);
