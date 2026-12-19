// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dos.h calls sdk-std uses. Those taking only numbers are safe.

use core::ffi::c_void;

use base_abi::{DosBuf, DosMutBuf, DosQid, DosStartupInfo, DosStatus, DosStr};

#[link(name = "dos.dll", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    pub fn DosBind(src: DosStr, dst: DosStr, mode: u32) -> DosStatus;
    pub fn DosMount(server_fid: u32, dst: DosStr, mode: u32, attach_args: DosBuf) -> DosStatus;
    pub fn DosPostSrv(name: DosStr, server_end: u32) -> DosStatus;
    pub fn DosWalk(path: DosStr, flags: u32, out_fid: *mut u32, out_qid: *mut DosQid) -> DosStatus;
    pub fn DosOpen(fid: u32, mode: u8, out_iounit: *mut u32) -> DosStatus;
    pub fn DosCreate(
        dir_fid: u32,
        name: DosStr,
        mode: u8,
        kind: u8,
        out_fid: *mut u32,
        out_qid: *mut DosQid,
        out_iounit: *mut u32,
    ) -> DosStatus;
    pub fn DosRead(fid: u32, offset: u64, out: DosMutBuf, out_read: *mut usize) -> DosStatus;
    pub fn DosWrite(fid: u32, offset: u64, in_: DosBuf, out_written: *mut usize) -> DosStatus;
    pub fn DosStat(fid: u32, out_stat: DosMutBuf, out_len: *mut usize) -> DosStatus;
    pub fn DosWstat(fid: u32, in_stat: DosBuf) -> DosStatus;
    pub safe fn DosRemove(fid: u32) -> DosStatus;
    pub safe fn DosClunk(fid: u32) -> DosStatus;
    pub fn DosPipe(out_a: *mut u32, out_b: *mut u32, flags: u32) -> DosStatus;
    pub safe fn DosShutdown(fid: u32, how: u32) -> DosStatus;
    pub fn DosSetCwd(path: DosStr) -> DosStatus;
    pub fn DosGetCwd(out: DosMutBuf, out_len: *mut usize) -> DosStatus;
    pub fn DosCreateProcess(
        exe_fid: u32,
        startup: *const DosStartupInfo,
        ns_flags: u32,
        cap_mask: u32,
        out_proc: *mut u64,
    ) -> DosStatus;
    pub fn DosWaitProcess(proc_: u64, timeout_ns: u64, out_exit_code: *mut i32) -> DosStatus;
    pub safe fn DosExitProcess(exit_code: i32) -> !;
    pub safe fn DosCloseHandle(handle: u64) -> DosStatus;
    pub fn DosQueryTime(out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> DosStatus;
    pub fn DosGetRandom(out: DosMutBuf) -> DosStatus;
    pub fn DosLoadDriver(sys_fid: u32, cfg: DosBuf, ports: DosBuf, out_driver_id: *mut u32) -> DosStatus;
    pub safe fn DosUnloadDriver(driver_id: u32, flags: u32) -> DosStatus;
    pub safe fn DosHeapAlloc(size: usize, align: usize) -> *mut c_void;
    pub fn DosHeapRealloc(ptr: *mut c_void, old_size: usize, new_size: usize, align: usize) -> *mut c_void;
    pub fn DosHeapFree(ptr: *mut c_void, size: usize, align: usize);
    pub safe fn DosGetStartupInfo() -> *const DosStartupInfo;
    pub fn DosAbort(code: DosStatus, reason: DosStr) -> !;
}

pub fn str(s: &str) -> DosStr {
    DosStr { ptr: s.as_ptr() as usize, len: s.len() }
}

pub fn buf(b: &[u8]) -> DosBuf {
    DosBuf { ptr: b.as_ptr() as usize, len: b.len() }
}

pub fn buf_mut(b: &mut [u8]) -> DosMutBuf {
    DosMutBuf { ptr: b.as_mut_ptr() as usize, len: b.len() }
}

pub fn ok(s: DosStatus) -> Result<(), DosStatus> {
    if s == base_abi::DOS_OK { Ok(()) } else { Err(s) }
}
