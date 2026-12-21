// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The mtos.h calls sdk-std uses. Those taking only numbers are safe.

use core::ffi::c_void;

use base_abi::{MtBuf, MtMutBuf, MtQid, MtStartupInfo, MtStatus, MtStr};

#[link(name = "mtos.dll", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    pub fn MtBind(src: MtStr, dst: MtStr, mode: u32) -> MtStatus;
    pub fn MtMount(server_fid: u32, dst: MtStr, mode: u32, attach_args: MtBuf) -> MtStatus;
    pub fn MtPostSrv(name: MtStr, server_end: u32) -> MtStatus;
    pub fn MtWalk(path: MtStr, flags: u32, out_fid: *mut u32, out_qid: *mut MtQid) -> MtStatus;
    pub fn MtOpen(fid: u32, mode: u8, out_iounit: *mut u32) -> MtStatus;
    pub fn MtCreate(
        dir_fid: u32,
        name: MtStr,
        mode: u8,
        kind: u8,
        out_fid: *mut u32,
        out_qid: *mut MtQid,
        out_iounit: *mut u32,
    ) -> MtStatus;
    pub fn MtRead(fid: u32, offset: u64, out: MtMutBuf, out_read: *mut usize) -> MtStatus;
    pub fn MtWrite(fid: u32, offset: u64, in_: MtBuf, out_written: *mut usize) -> MtStatus;
    pub fn MtStat(fid: u32, out_stat: MtMutBuf, out_len: *mut usize) -> MtStatus;
    pub fn MtWstat(fid: u32, in_stat: MtBuf) -> MtStatus;
    pub safe fn MtRemove(fid: u32) -> MtStatus;
    pub safe fn MtClunk(fid: u32) -> MtStatus;
    pub fn MtPipe(out_a: *mut u32, out_b: *mut u32, flags: u32) -> MtStatus;
    pub safe fn MtShutdown(fid: u32, how: u32) -> MtStatus;
    pub fn MtSetCwd(path: MtStr) -> MtStatus;
    pub fn MtGetCwd(out: MtMutBuf, out_len: *mut usize) -> MtStatus;
    pub fn MtCreateProcess(
        exe_fid: u32,
        startup: *const MtStartupInfo,
        ns_flags: u32,
        cap_mask: u32,
        out_proc: *mut u64,
    ) -> MtStatus;
    pub fn MtWaitProcess(proc_: u64, timeout_ns: u64, out_exit_code: *mut i32) -> MtStatus;
    pub safe fn MtExitProcess(exit_code: i32) -> !;
    pub safe fn MtCloseHandle(handle: u64) -> MtStatus;
    pub fn MtQueryTime(out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> MtStatus;
    pub fn MtWaitAddress(addr: *const u32, expected: u32, flags: u32, timeout_ns: u64) -> MtStatus;
    pub fn MtGetRandom(out: MtMutBuf) -> MtStatus;
    pub fn MtLoadDriver(sys_fid: u32, cfg: MtBuf, ports: MtBuf, out_driver_id: *mut u32) -> MtStatus;
    pub safe fn MtUnloadDriver(driver_id: u32, flags: u32) -> MtStatus;
    pub safe fn MtHeapAlloc(size: usize, align: usize) -> *mut c_void;
    pub fn MtHeapRealloc(ptr: *mut c_void, old_size: usize, new_size: usize, align: usize) -> *mut c_void;
    pub fn MtHeapFree(ptr: *mut c_void, size: usize, align: usize);
    pub safe fn MtGetStartupInfo() -> *const MtStartupInfo;
    pub fn MtAbort(code: MtStatus, reason: MtStr) -> !;
}

pub fn str(s: &str) -> MtStr {
    MtStr { ptr: s.as_ptr() as usize, len: s.len() }
}

pub fn buf(b: &[u8]) -> MtBuf {
    MtBuf { ptr: b.as_ptr() as usize, len: b.len() }
}

pub fn buf_mut(b: &mut [u8]) -> MtMutBuf {
    MtMutBuf { ptr: b.as_mut_ptr() as usize, len: b.len() }
}

pub fn ok(s: MtStatus) -> Result<(), MtStatus> {
    if s == base_abi::MTOS_OK { Ok(()) } else { Err(s) }
}
