// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stands in for C:\MTOS\Programs\sm.exe until there is one: runs mtos.dll's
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

#[link(name = "mtos.dll", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn MtWrite(fid: u32, offset: u64, buf: MtBuf, out_written: *mut usize) -> MtStatus;
    fn MtGetCwd(out: MtMutBuf, out_len: *mut usize) -> MtStatus;
    fn MtWalk(path: MtStr, flags: u32, out_fid: *mut u32, out_qid: *mut MtQid) -> MtStatus;
    fn MtOpen(fid: u32, mode: u8, out_iounit: *mut u32) -> MtStatus;
    fn MtClunk(fid: u32) -> MtStatus;
    fn MtCreateProcess(exe_fid: u32, startup: *const MtStartupInfo, ns_flags: u32, cap_mask: u32, out: *mut u64) -> MtStatus;
    fn MtWaitProcess(proc_: u64, timeout_ns: u64, out_exit_code: *mut i32) -> MtStatus;
    fn MtCreateThread(entry: unsafe extern "C" fn(*mut c_void), arg: *mut c_void, stack_size: usize, out: *mut u64) -> MtStatus;
    fn MtWaitThread(thread: u64, timeout_ns: u64, out_exit_code: *mut i32) -> MtStatus;
    fn MtCloseHandle(handle: u64) -> MtStatus;
    fn MtHeapAlloc(size: usize, align: usize) -> *mut c_void;
    fn MtHeapRealloc(ptr: *mut c_void, old_size: usize, new_size: usize, align: usize) -> *mut c_void;
    fn MtHeapFree(ptr: *mut c_void, size: usize, align: usize);
    fn MtGetStartupInfo() -> *const MtStartupInfo;
    fn MtAbort(code: MtStatus, reason: MtStr) -> !;
    fn LdrLoad(name: MtStr, out_module: *mut u64) -> MtStatus;
    fn LdrUnload(module: u64) -> MtStatus;
    fn LdrGetSymbol(module: u64, symbol: MtStr, out_addr: *mut *mut c_void) -> MtStatus;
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
static NOTE: MtNote = MtNote { namesz: 5, descsz: 8, kind: MT_KIND_EXE, name: *b"MTOS\0\0\0\0", desc: [MTOS_API_VERSION, 0] };

#[thread_local]
static TLS: Cell<u32> = Cell::new(7);

static OUT: AtomicU32 = AtomicU32::new(MTOS_INVALID_FID);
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
    unsafe { MtAbort(MTOS_ERR_IO, s(b"ldrtest: panic")) }
}

fn s(b: &[u8]) -> MtStr {
    MtStr { ptr: b.as_ptr() as usize, len: b.len() }
}

fn say(b: &[u8]) {
    let mut n = 0;
    // SAFETY: b and n are live for the call.
    let _ = unsafe { MtWrite(OUT.load(Ordering::Acquire), 0, MtBuf { ptr: b.as_ptr() as usize, len: b.len() }, &mut n) };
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
extern "C" fn _start(info: *const MtStartupInfo) -> i32 {
    // SAFETY: mtos.dll passes the startup info the kernel mapped for the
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

fn run(info: &MtStartupInfo) -> Result<(), &'static [u8]> {
    check(b"init array", INIT.load(Ordering::Acquire))?;
    // SAFETY: no arguments.
    let same = unsafe { MtGetStartupInfo() } == info as *const MtStartupInfo;
    check(b"startup info", same && info.abi_version == MTOS_API_VERSION && info.argc >= 1)?;

    for (size, align) in [(1, 1), (24, 8), (100, 16), (5000, 64), (40000, 16), (100, 8192)] {
        // SAFETY: p is written within size and freed with the size and
        // align it was allocated with.
        unsafe {
            let p = MtHeapAlloc(size, align) as *mut u8;
            check(b"heap alloc", !p.is_null() && p as usize % align == 0)?;
            p.write_bytes(0xa5, size);
            let q = MtHeapRealloc(p as *mut c_void, size, 2 * size, align) as *mut u8;
            check(b"heap realloc", !q.is_null() && q.add(size - 1).read() == 0xa5)?;
            MtHeapFree(q as *mut c_void, 2 * size, align);
        }
    }
    // SAFETY: no memory is passed.
    check(b"heap size 0", unsafe { MtHeapAlloc(0, 16) } as usize == 16)?;

    check(b"tls", TLS.get() == 7)?;
    TLS.set(8);
    let seen = AtomicU32::new(0);
    let (mut h, mut code) = (0, -1);
    // SAFETY: seen outlives the thread, which is waited for below.
    let r = unsafe { MtCreateThread(thread, &seen as *const AtomicU32 as *mut c_void, 0, &mut h) };
    check(b"MtCreateThread", r == MTOS_OK)?;
    // SAFETY: code is live for the call.
    let r = unsafe { MtWaitThread(h, MTOS_TIMEOUT_INFINITE, &mut code) };
    check(b"MtWaitThread", r == MTOS_OK && code == 0)?;
    // SAFETY: no memory is passed.
    let _ = unsafe { MtCloseHandle(h) };
    check(b"thread tls", seen.load(Ordering::Acquire) == 7 && TLS.get() == 8)?;

    let (mut m, mut p) = (0, core::ptr::null_mut());
    // SAFETY (the Ldr* calls): names and outputs are live for each call.
    let r = unsafe { LdrLoad(s(b"mtos.dll"), &mut m) };
    check(b"LdrLoad mtos.dll", r == MTOS_OK)?;
    // SAFETY: as above.
    let r = unsafe { LdrGetSymbol(m, s(b"MtWrite"), &mut p) };
    check(b"LdrGetSymbol", r == MTOS_OK && p as usize == MtWrite as *const () as usize)?;
    // SAFETY: as above.
    check(b"LdrUnload mtos.dll", unsafe { LdrUnload(m) } == MTOS_ERR_BUSY)?;
    // SAFETY: as above.
    check(b"LdrLoad missing", unsafe { LdrLoad(s(b"nope.dll"), &mut m) } == MTOS_ERR_NOT_FOUND)?;
    // SAFETY: as above.
    check(b"LdrLoad path", unsafe { LdrLoad(s(b"..\\x.dll"), &mut m) } == MTOS_ERR_INVALID_ARG)?;

    let mut b = [0u8; 64];
    let mut n = 0;
    // SAFETY: b and n are live for the call.
    let r = unsafe { MtGetCwd(MtMutBuf { ptr: b.as_mut_ptr() as usize, len: b.len() }, &mut n) };
    check(b"MtGetCwd", r == MTOS_OK && b.get(..n) == Some(b"C:\\".as_slice()))?;

    // stdtest.exe runs sdk-std, on this process's stdio.
    let path = b"C:\\MTOS\\Programs\\stdtest.exe";
    let (mut f, mut q, mut iounit) = (0, MtQid { kind: 0, _pad: [0; 3], version: 0, path: 0 }, 0);
    // SAFETY: path, f and q are live for the call.
    check(b"MtWalk stdtest.exe", unsafe { MtWalk(s(path), 0, &mut f, &mut q) } == MTOS_OK)?;
    let argv = [s(path)];
    let st = MtStartupInfo {
        abi_version: MTOS_API_VERSION,
        flags: 0,
        stdin_fid: info.stdin_fid,
        stdout_fid: info.stdout_fid,
        stderr_fid: info.stderr_fid,
        argc: 1,
        argv: argv.as_ptr() as usize,
        cwd: MtStr { ptr: 0, len: 0 },
        cap_mask: MTOS_CAP_ALL,
        reserved0: 0,
    };
    let mut h = 0;
    // SAFETY: iounit, st, argv and h are live for the calls; the kernel
    // copies the startup info.
    let r = unsafe { MtOpen(f, 0, &mut iounit) == MTOS_OK && MtCreateProcess(f, &st, MTOS_NS_COPY, MTOS_CAP_ALL, &mut h) == MTOS_OK };
    // SAFETY: no memory is passed.
    let _ = unsafe { MtClunk(f) };
    check(b"MtCreateProcess", r)?;
    code = -1;
    // SAFETY: code is live for the call.
    let r = unsafe { MtWaitProcess(h, MTOS_TIMEOUT_INFINITE, &mut code) };
    // SAFETY: no memory is passed.
    let _ = unsafe { MtCloseHandle(h) };
    check(b"stdtest.exe", r == MTOS_OK && code == 0)?;
    Ok(())
}
