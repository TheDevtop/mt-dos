// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stands in for C:\DOS\Programs\sm.exe until there is one: runs dos.dll's
//! loader, heap, static TLS and threads, and says on stdout how it went
//! for xtask test-qemu.

#![no_std]
#![no_main]
#![feature(thread_local)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use base_abi::*;

#[link(name = "dos.dll", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn DosWrite(fid: u32, offset: u64, buf: DosBuf, out_written: *mut usize) -> DosStatus;
    fn DosGetCwd(out: DosMutBuf, out_len: *mut usize) -> DosStatus;
    fn DosWalk(path: DosStr, flags: u32, out_fid: *mut u32, out_qid: *mut DosQid) -> DosStatus;
    fn DosOpen(fid: u32, mode: u8, out_iounit: *mut u32) -> DosStatus;
    fn DosClunk(fid: u32) -> DosStatus;
    fn DosCreateProcess(exe_fid: u32, startup: *const DosStartupInfo, ns_flags: u32, cap_mask: u32, out: *mut u64) -> DosStatus;
    fn DosWaitProcess(proc_: u64, timeout_ns: u64, out_exit_code: *mut i32) -> DosStatus;
    fn DosCreateThread(entry: unsafe extern "C" fn(*mut c_void), arg: *mut c_void, stack_size: usize, out: *mut u64) -> DosStatus;
    fn DosWaitThread(thread: u64, timeout_ns: u64, out_exit_code: *mut i32) -> DosStatus;
    fn DosCloseHandle(handle: u64) -> DosStatus;
    fn DosHeapAlloc(size: usize, align: usize) -> *mut c_void;
    fn DosHeapRealloc(ptr: *mut c_void, old_size: usize, new_size: usize, align: usize) -> *mut c_void;
    fn DosHeapFree(ptr: *mut c_void, size: usize, align: usize);
    fn DosGetStartupInfo() -> *const DosStartupInfo;
    fn DosAbort(code: DosStatus, reason: DosStr) -> !;
    fn LdrLoad(name: DosStr, out_module: *mut u64) -> DosStatus;
    fn LdrUnload(module: u64) -> DosStatus;
    fn LdrGetSymbol(module: u64, symbol: DosStr, out_addr: *mut *mut c_void) -> DosStatus;
}

#[repr(C, align(4))]
struct MtNote {
    namesz: u32,
    descsz: u32,
    kind: u32,
    name: [u8; 8],
    desc: [u32; 2],
}

#[unsafe(link_section = ".mtnote")]
#[used]
static NOTE: MtNote = MtNote { namesz: 7, descsz: 8, kind: MT_KIND_EXE, name: *b"MT-DOS\0\0", desc: [DOS_API_VERSION, 0] };

#[thread_local]
static TLS: Cell<u32> = Cell::new(7);

static OUT: AtomicU32 = AtomicU32::new(DOS_INVALID_FID);
static INIT: AtomicBool = AtomicBool::new(false);

extern "C" fn init() {
    INIT.store(true, Ordering::Release);
}

extern "C" fn fini() {
    say(b"ldrtest: fini\n");
}

#[used]
#[unsafe(link_section = ".init_array")]
static INIT_ARRAY: extern "C" fn() = init;

#[used]
#[unsafe(link_section = ".fini_array")]
static FINI_ARRAY: extern "C" fn() = fini;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: the reason is a static string.
    unsafe { DosAbort(DOS_ERR_IO, s(b"ldrtest: panic")) }
}

fn s(b: &[u8]) -> DosStr {
    DosStr { ptr: b.as_ptr() as usize, len: b.len() }
}

fn say(b: &[u8]) {
    let mut n = 0;
    // SAFETY: b and n are live for the call.
    let _ = unsafe { DosWrite(OUT.load(Ordering::Acquire), 0, DosBuf { ptr: b.as_ptr() as usize, len: b.len() }, &mut n) };
}

fn check(what: &'static [u8], ok: bool) -> Result<(), &'static [u8]> {
    if ok { Ok(()) } else { Err(what) }
}

unsafe extern "C" fn thread(arg: *mut c_void) {
    // SAFETY: run passes an AtomicU32 that outlives this thread.
    let seen = unsafe { &*(arg as *const AtomicU32) };
    seen.store(TLS.get(), Ordering::Release);
    TLS.set(9);
}

#[unsafe(no_mangle)]
extern "C" fn _start(info: *const DosStartupInfo) -> i32 {
    // SAFETY: dos.dll passes the startup info the kernel mapped for the
    // life of the process.
    let info = unsafe { &*info };
    OUT.store(info.stdout_fid, Ordering::Release);
    match run(info) {
        Ok(()) => {
            say(b"ldrtest: ok\n");
            0
        }
        Err(what) => {
            say(b"ldrtest: ");
            say(what);
            say(b" failed\n");
            1
        }
    }
}

fn run(info: &DosStartupInfo) -> Result<(), &'static [u8]> {
    check(b"init array", INIT.load(Ordering::Acquire))?;
    // SAFETY: no arguments.
    let same = unsafe { DosGetStartupInfo() } == info as *const DosStartupInfo;
    check(b"startup info", same && info.abi_version == DOS_API_VERSION && info.argc >= 1)?;

    for (size, align) in [(1, 1), (24, 8), (100, 16), (5000, 64), (40000, 16), (100, 8192)] {
        // SAFETY: p is written within size and freed with the size and
        // align it was allocated with.
        unsafe {
            let p = DosHeapAlloc(size, align) as *mut u8;
            check(b"heap alloc", !p.is_null() && p as usize % align == 0)?;
            p.write_bytes(0xa5, size);
            let q = DosHeapRealloc(p as *mut c_void, size, 2 * size, align) as *mut u8;
            check(b"heap realloc", !q.is_null() && q.add(size - 1).read() == 0xa5)?;
            DosHeapFree(q as *mut c_void, 2 * size, align);
        }
    }
    // SAFETY: no memory is passed.
    check(b"heap size 0", unsafe { DosHeapAlloc(0, 16) } as usize == 16)?;

    check(b"tls", TLS.get() == 7)?;
    TLS.set(8);
    let seen = AtomicU32::new(0);
    let (mut h, mut code) = (0, -1);
    // SAFETY: seen outlives the thread, which is waited for below.
    let r = unsafe { DosCreateThread(thread, &seen as *const AtomicU32 as *mut c_void, 0, &mut h) };
    check(b"DosCreateThread", r == DOS_OK)?;
    // SAFETY: code is live for the call.
    let r = unsafe { DosWaitThread(h, DOS_TIMEOUT_INFINITE, &mut code) };
    check(b"DosWaitThread", r == DOS_OK && code == 0)?;
    // SAFETY: no memory is passed.
    let _ = unsafe { DosCloseHandle(h) };
    check(b"thread tls", seen.load(Ordering::Acquire) == 7 && TLS.get() == 8)?;

    let (mut m, mut p) = (0, core::ptr::null_mut());
    // SAFETY (the Ldr* calls): names and outputs are live for each call.
    let r = unsafe { LdrLoad(s(b"dos.dll"), &mut m) };
    check(b"LdrLoad dos.dll", r == DOS_OK)?;
    // SAFETY: as above.
    let r = unsafe { LdrGetSymbol(m, s(b"DosWrite"), &mut p) };
    check(b"LdrGetSymbol", r == DOS_OK && p as usize == DosWrite as *const () as usize)?;
    // SAFETY: as above.
    check(b"LdrUnload dos.dll", unsafe { LdrUnload(m) } == DOS_ERR_BUSY)?;
    // SAFETY: as above.
    check(b"LdrLoad missing", unsafe { LdrLoad(s(b"nope.dll"), &mut m) } == DOS_ERR_NOT_FOUND)?;
    // SAFETY: as above.
    check(b"LdrLoad path", unsafe { LdrLoad(s(b"..\\x.dll"), &mut m) } == DOS_ERR_INVALID_ARG)?;

    let mut b = [0u8; 64];
    let mut n = 0;
    // SAFETY: b and n are live for the call.
    let r = unsafe { DosGetCwd(DosMutBuf { ptr: b.as_mut_ptr() as usize, len: b.len() }, &mut n) };
    check(b"DosGetCwd", r == DOS_OK && b.get(..n) == Some(b"C:\\".as_slice()))?;

    // stdtest.exe runs sdk-std, on this process's stdio.
    let path = b"C:\\DOS\\Programs\\stdtest.exe";
    let (mut f, mut q, mut iounit) = (0, DosQid { kind: 0, _pad: [0; 3], version: 0, path: 0 }, 0);
    // SAFETY: path, f and q are live for the call.
    check(b"DosWalk stdtest.exe", unsafe { DosWalk(s(path), 0, &mut f, &mut q) } == DOS_OK)?;
    let argv = [s(path)];
    let st = DosStartupInfo {
        abi_version: DOS_API_VERSION,
        flags: 0,
        stdin_fid: info.stdin_fid,
        stdout_fid: info.stdout_fid,
        stderr_fid: info.stderr_fid,
        argc: 1,
        argv: argv.as_ptr() as usize,
        cwd: DosStr { ptr: 0, len: 0 },
        cap_mask: DOS_CAP_ALL,
        reserved0: 0,
    };
    let mut h = 0;
    // SAFETY: iounit, st, argv and h are live for the calls; the kernel
    // copies the startup info.
    let r = unsafe { DosOpen(f, 0, &mut iounit) == DOS_OK && DosCreateProcess(f, &st, DOS_NS_COPY, DOS_CAP_ALL, &mut h) == DOS_OK };
    // SAFETY: no memory is passed.
    let _ = unsafe { DosClunk(f) };
    check(b"DosCreateProcess", r)?;
    code = -1;
    // SAFETY: code is live for the call.
    let r = unsafe { DosWaitProcess(h, DOS_TIMEOUT_INFINITE, &mut code) };
    // SAFETY: no memory is passed.
    let _ = unsafe { DosCloseHandle(h) };
    check(b"stdtest.exe", r == DOS_OK && code == 0)?;
    Ok(())
}
