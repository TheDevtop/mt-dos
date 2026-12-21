// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod serve;
mod wire;

pub use serve::{encode_vec, rerror, serve};
pub use wire::{Header, Msg, decode, dir_read, encode, twalk, valid_name};

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_UNSUPPORTED, MtStatus};

pub const PROTO_VERSION: &str = "MTOS-1.0";
pub const HEADER_LEN: usize = 7;
pub const DEFAULT_MSIZE: u32 = 65_536;
pub const MAX_MSIZE: u32 = 1_048_576;
pub const NO_TAG: u16 = 0xFFFF;
pub const NO_FID: u32 = 0xFFFF_FFFF;
// Rread/Twrite framing overhead: iounit == 0 means msize - IOHDR.
pub const IOHDR: u32 = 23;
pub const MAXWELEM: usize = 16;

pub const TVERSION: u8 = 100;
pub const RVERSION: u8 = 101;
pub const TATTACH: u8 = 104;
pub const RATTACH: u8 = 105;
pub const RERROR: u8 = 107;
pub const TFLUSH: u8 = 108;
pub const RFLUSH: u8 = 109;
pub const TWALK: u8 = 110;
pub const RWALK: u8 = 111;
pub const TOPEN: u8 = 112;
pub const ROPEN: u8 = 113;
pub const TCREATE: u8 = 114;
pub const RCREATE: u8 = 115;
pub const TREAD: u8 = 116;
pub const RREAD: u8 = 117;
pub const TWRITE: u8 = 118;
pub const RWRITE: u8 = 119;
pub const TCLUNK: u8 = 120;
pub const RCLUNK: u8 = 121;
pub const TREMOVE: u8 = 122;
pub const RREMOVE: u8 = 123;
pub const TSTAT: u8 = 124;
pub const RSTAT: u8 = 125;
pub const TWSTAT: u8 = 126;
pub const RWSTAT: u8 = 127;
pub const TSHUTDOWN: u8 = 128;
pub const RSHUTDOWN: u8 = 129;
pub const TRING: u8 = 130;
pub const RRING: u8 = 131;

pub const QID_FILE: u8 = 0x00;
pub const QID_RING: u8 = 0x08;
pub const QID_EXCL: u8 = 0x20;
pub const QID_APPEND: u8 = 0x40;
pub const QID_DIR: u8 = 0x80;
pub const QID_LEN: usize = 13;

pub const OREAD: u8 = 0;
pub const OWRITE: u8 = 1;
pub const ORDWR: u8 = 2;
pub const OTRUNC: u8 = 0x10;
pub const OAPPEND: u8 = 0x20;

pub const SHUT_READ: u8 = 1;
pub const SHUT_WRITE: u8 = 2;
pub const SHUT_BOTH: u8 = 3;

pub const STAT_READ: u32 = 1 << 0;
pub const STAT_WRITE: u32 = 1 << 1;
pub const STAT_EXEC: u32 = 1 << 2;
pub const STAT_RDONLY_VOL: u32 = 1 << 3;
pub const STAT_HIDDEN: u32 = 1 << 4;
pub const STAT_SYSTEM: u32 = 1 << 5;

pub const STAT_MIN_LEN: usize = 37;
pub const STAT_NAME_MAX: usize = 255;

// Twstat sentinels: leave the field unchanged.
pub const WSTAT_KEEP_MODE: u32 = u32::MAX;
pub const WSTAT_KEEP_SIZE: u64 = u64::MAX;
pub const WSTAT_KEEP_MTIME: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Qid {
    pub kind: u8,
    pub version: u32,
    pub path: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub qid: Qid,
    pub mode: u32,
    pub size: u64,
    pub mtime_ns: u64,
    name: [u8; STAT_NAME_MAX],
    name_len: u8,
}

impl Stat {
    pub const fn new(qid: Qid, mode: u32, size: u64, mtime_ns: u64) -> Stat {
        Stat { qid, mode, size, mtime_ns, name: [0; STAT_NAME_MAX], name_len: 0 }
    }

    pub const fn unset() -> Stat {
        Stat::new(Qid { kind: 0, version: 0, path: 0 }, WSTAT_KEEP_MODE, WSTAT_KEEP_SIZE, WSTAT_KEEP_MTIME)
    }

    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("")
    }

    pub fn set_name(&mut self, name: &str) -> Result<(), MtStatus> {
        if name.len() > STAT_NAME_MAX || name.contains('\0') {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        self.name[..name.len()].copy_from_slice(name.as_bytes());
        self.name_len = name.len() as u8;
        Ok(())
    }

    pub fn wire_len(&self) -> usize {
        STAT_MIN_LEN + self.name_len as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReqCtx {
    pub client: ClientId,
    pub tag: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WalkResult {
    pub nwqid: u16,
    pub wqid: [Qid; MAXWELEM],
}

impl WalkResult {
    pub fn qids(&self) -> &[Qid] {
        &self.wqid[..(self.nwqid as usize).min(MAXWELEM)]
    }
}

pub trait Server {
    fn version(&mut self, ctx: ReqCtx, msize: u32, version: &str) -> Result<(u32, &str), MtStatus>;
    fn attach(&mut self, ctx: ReqCtx, fid: u32, attach_args: &[u8]) -> Result<Qid, MtStatus>;
    fn flush(&mut self, ctx: ReqCtx, old_tag: u16) -> Result<(), MtStatus>;
    fn walk(&mut self, ctx: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus>;
    fn open(&mut self, ctx: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus>;
    fn create(&mut self, ctx: ReqCtx, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), MtStatus>;
    fn read(&mut self, ctx: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus>;
    fn write(&mut self, ctx: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus>;
    fn stat(&mut self, ctx: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus>;
    fn wstat(&mut self, ctx: ReqCtx, fid: u32, stat: &Stat) -> Result<(), MtStatus>;
    fn remove(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus>;
    fn clunk(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus>;
    fn shutdown(&mut self, _ctx: ReqCtx, _fid: u32, _how: u8) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }
    fn attach_ring(&mut self, _ctx: ReqCtx, _fid: u32, _tx: u32, _rx: u32) -> Result<(u64, u32), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }
}
