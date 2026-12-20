// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fids, the namespace and the cwd.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BUFFER_TOO_SMALL, MTOS_ERR_IO, MTOS_INVALID_FID, MtQid, MtStatus};

use crate::ffi::{self, buf, buf_mut, ok, str};

// Open modes and create kinds, as base-proto has them.
pub const OREAD: u8 = 0;
pub const OWRITE: u8 = 1;
pub const ORDWR: u8 = 2;
pub const OTRUNC: u8 = 0x10;
pub const OAPPEND: u8 = 0x20;
pub const QID_FILE: u8 = 0x00;
pub const QID_DIR: u8 = 0x80;

const NO_QID: MtQid = MtQid { kind: 0, _pad: [0; 3], version: 0, path: 0 };

/// A fid of this process, clunked when dropped.
pub struct Fid {
    fid: u32,
    qid: MtQid,
}

impl Drop for Fid {
    fn drop(&mut self) {
        let _ = ffi::MtClunk(self.fid);
    }
}

/// path, walked but not opened.
pub fn walk(path: &str) -> Result<Fid, MtStatus> {
    let mut f = Fid { fid: MTOS_INVALID_FID, qid: NO_QID };
    // SAFETY: path, fid and qid are live for the call.
    ok(unsafe { ffi::MtWalk(str(path), 0, &mut f.fid, &mut f.qid) })?;
    Ok(f)
}

/// path, opened with mode.
pub fn open(path: &str, mode: u8) -> Result<Fid, MtStatus> {
    let f = walk(path)?;
    f.open(mode)?;
    Ok(f)
}

/// MtPipe: the two ends of a new stream pipe.
pub fn pipe() -> Result<(Fid, Fid), MtStatus> {
    let (mut a, mut b) = (MTOS_INVALID_FID, MTOS_INVALID_FID);
    // SAFETY: a and b are live for the call.
    ok(unsafe { ffi::MtPipe(&mut a, &mut b, base_abi::MTOS_PIPE_STREAM) })?;
    Ok((Fid { fid: a, qid: NO_QID }, Fid { fid: b, qid: NO_QID }))
}

impl Fid {
    /// The fid number, as MtStartupInfo and Process::spawn take it.
    pub fn raw(&self) -> u32 {
        self.fid
    }

    pub fn qid(&self) -> MtQid {
        self.qid
    }

    pub fn is_dir(&self) -> bool {
        self.qid.kind & QID_DIR != 0
    }

    /// Opens a walked fid; returns its iounit.
    pub fn open(&self, mode: u8) -> Result<u32, MtStatus> {
        let mut iounit = 0;
        // SAFETY: iounit is live for the call.
        ok(unsafe { ffi::MtOpen(self.fid, mode, &mut iounit) })?;
        Ok(iounit)
    }

    /// Creates name in this directory, open with mode; kind is QID_FILE
    /// or QID_DIR.
    pub fn create(&self, name: &str, mode: u8, kind: u8) -> Result<Fid, MtStatus> {
        let mut f = Fid { fid: MTOS_INVALID_FID, qid: NO_QID };
        let mut iounit = 0;
        // SAFETY: name and the outputs are live for the call.
        ok(unsafe { ffi::MtCreate(self.fid, str(name), mode, kind, &mut f.fid, &mut f.qid, &mut iounit) })?;
        Ok(f)
    }

    /// Up to buf.len() bytes at offset; 0 at the end.
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus> {
        read(self.fid, offset, buf)
    }

    pub fn write(&self, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let mut n = 0;
        // SAFETY: data and n are live for the call.
        ok(unsafe { ffi::MtWrite(self.fid, offset, buf(data), &mut n) })?;
        Ok(n)
    }

    /// Writes all of data from offset, however many writes it takes.
    pub fn write_all(&self, offset: u64, data: &[u8]) -> Result<(), MtStatus> {
        write_all(self.fid, offset, data)
    }

    /// Everything from offset 0 to the end.
    pub fn read_to_end(&self) -> Result<Vec<u8>, MtStatus> {
        let mut v = Vec::new();
        let mut b = [0u8; 4096];
        loop {
            let n = self.read(v.len() as u64, &mut b)?;
            if n == 0 {
                return Ok(v);
            }
            v.extend_from_slice(&b[..n]);
        }
    }

    /// The stat, as base-proto encodes it.
    pub fn stat(&self) -> Result<Vec<u8>, MtStatus> {
        let mut v = vec![0u8; 128];
        loop {
            let mut n = 0;
            // SAFETY: v and n are live for the call.
            match ok(unsafe { ffi::MtStat(self.fid, buf_mut(&mut v), &mut n) }) {
                Ok(()) => {
                    v.truncate(n);
                    return Ok(v);
                }
                Err(MTOS_ERR_BUFFER_TOO_SMALL) => v.resize(n, 0),
                Err(e) => return Err(e),
            }
        }
    }

    /// stat, as base-proto encodes it.
    pub fn wstat(&self, stat: &[u8]) -> Result<(), MtStatus> {
        // SAFETY: stat is live for the call.
        ok(unsafe { ffi::MtWstat(self.fid, buf(stat)) })
    }

    /// Removes the file; the fid is gone either way.
    pub fn remove(self) -> Result<(), MtStatus> {
        let r = ok(ffi::MtRemove(self.fid));
        core::mem::forget(self);
        r
    }

    pub fn shutdown(&self, how: u32) -> Result<(), MtStatus> {
        ok(ffi::MtShutdown(self.fid, how))
    }
}

/// Up to buf.len() bytes of a raw fid, such as stdin(), at offset; 0 at
/// the end.
pub fn read(fid: u32, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus> {
    let mut n = 0;
    // SAFETY: buf and n are live for the call.
    ok(unsafe { ffi::MtRead(fid, offset, buf_mut(buf), &mut n) })?;
    Ok(n)
}

/// Writes all of data to a raw fid, such as stdout(), from offset.
pub fn write_all(fid: u32, mut offset: u64, mut data: &[u8]) -> Result<(), MtStatus> {
    while !data.is_empty() {
        let mut n = 0;
        // SAFETY: data and n are live for the call.
        ok(unsafe { ffi::MtWrite(fid, offset, buf(data), &mut n) })?;
        if n == 0 {
            return Err(MTOS_ERR_IO);
        }
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

pub fn set_cwd(path: &str) -> Result<(), MtStatus> {
    // SAFETY: path is live for the call.
    ok(unsafe { ffi::MtSetCwd(str(path)) })
}

pub fn cwd() -> Result<String, MtStatus> {
    let mut v = vec![0u8; 256];
    loop {
        let mut n = 0;
        // SAFETY: v and n are live for the call.
        match ok(unsafe { ffi::MtGetCwd(buf_mut(&mut v), &mut n) }) {
            Ok(()) => {
                v.truncate(n);
                return String::from_utf8(v).map_err(|_| MTOS_ERR_IO);
            }
            Err(MTOS_ERR_BUFFER_TOO_SMALL) => v.resize(n, 0),
            Err(e) => return Err(e),
        }
    }
}

/// MtBind: mode is MTOS_BIND_REPLACE, _BEFORE or _AFTER, with
/// MTOS_BIND_CREATE or not.
pub fn bind(src: &str, dst: &str, mode: u32) -> Result<(), MtStatus> {
    // SAFETY: src and dst are live for the call.
    ok(unsafe { ffi::MtBind(str(src), str(dst), mode) })
}

/// MtMount: mounts the \srv\ entry server is open on at dst.
pub fn mount(server: &Fid, dst: &str, mode: u32, attach_args: &[u8]) -> Result<(), MtStatus> {
    // SAFETY: dst and attach_args are live for the call.
    ok(unsafe { ffi::MtMount(server.fid, str(dst), mode, buf(attach_args)) })
}

/// MtPostSrv: \srv\name, served through the pipe end server_end.
pub fn post_srv(name: &str, server_end: &Fid) -> Result<(), MtStatus> {
    // SAFETY: name is live for the call.
    ok(unsafe { ffi::MtPostSrv(str(name), server_end.fid) })
}
