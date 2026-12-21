// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! mtos.dll: the mtos.h v1 C ABI. Every export checks its buffers and
//! required output pointers, and returns MTOS_ERR_INVALID_ARG for a bad
//! one before anything else happens. A buffer of length 0 is never read;
//! any other must have a non-null pointer and not wrap. Paths and names
//! must be UTF-8 without NUL.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]
#![allow(non_snake_case)]

use core::ffi::c_void;

use base_abi::*;
use mtdll_ldr as ldr;
use mtdll_rt::{self as rt, heap, tls};
use mtdll_sys as sys;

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
static NOTE: MtNote = MtNote { namesz: 5, descsz: 8, kind: MT_KIND_DLL, name: *b"MTOS\0\0\0\0", desc: [MTOS_API_VERSION, 0] };

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    rt::abort(MTOS_ERR_IO, b"mtos.dll: panic")
}

/// # Safety
///
/// If len > 0, ptr..ptr+len must be readable for 'a.
unsafe fn buf<'a>(ptr: usize, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr == 0 || len > isize::MAX as usize || ptr.checked_add(len).is_none() {
        return None;
    }
    // SAFETY: per the caller.
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

/// # Safety
///
/// If len > 0, ptr..ptr+len must be writable and not otherwise used for 'a.
unsafe fn buf_mut<'a>(ptr: usize, len: usize) -> Option<&'a mut [u8]> {
    if len == 0 {
        return Some(&mut []);
    }
    if ptr == 0 || len > isize::MAX as usize || ptr.checked_add(len).is_none() {
        return None;
    }
    // SAFETY: per the caller.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) })
}

/// A path or name: UTF-8 without NUL.
///
/// # Safety
///
/// As for buf.
unsafe fn name<'a>(s: MtStr) -> Option<&'a [u8]> {
    // SAFETY: per the caller.
    let b = unsafe { buf(s.ptr, s.len) }?;
    (core::str::from_utf8(b).is_ok() && !b.contains(&0)).then_some(b)
}

/// # Safety
///
/// p must be null or valid for writes for 'a.
unsafe fn out<'a, T>(p: *mut T) -> Option<&'a mut T> {
    // SAFETY: per the caller.
    unsafe { p.as_mut() }
}

fn status(r: Result<(), MtStatus>) -> MtStatus {
    r.err().unwrap_or(MTOS_OK)
}

// The kernel starts thread 0 here with the startup info and the exe's
// bias in the first two argument registers. start relocates mtos.dll and
// links the exe; the TLS bytes it returns come off the top of the stack
// for main.

/// # Safety
///
/// Only the kernel enters here, as thread 0 of a new process.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn LdrInitializeThunk(info: *const MtStartupInfo) -> ! {
    core::arch::naked_asm!(
        "lea rdx, [rip + __ehdr_start]",
        "and rsp, -16",
        "call {start}",
        "sub rsp, rax",
        "and rsp, -16",
        "mov rdi, rsp",
        "call {main}",
        "ud2",
        start = sym ldr::start,
        main = sym ldr::main,
    )
}

/// # Safety
///
/// Only the kernel enters here, as thread 0 of a new process.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn LdrInitializeThunk(info: *const MtStartupInfo) -> ! {
    core::arch::naked_asm!(
        "adrp x2, __ehdr_start",
        "add x2, x2, :lo12:__ehdr_start",
        "bl {start}",
        "mov x9, sp",
        "sub x9, x9, x0",
        "and x9, x9, #0xfffffffffffffff0",
        "mov sp, x9",
        "mov x0, sp",
        "bl {main}",
        "brk #0",
        start = sym ldr::start,
        main = sym ldr::main,
    )
}

// Namespace, CWD & I/O

/// # Safety
///
/// src and dst as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtBind(src: MtStr, dst: MtStr, mode: u32) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(src), Some(dst)) = (unsafe { name(src) }, unsafe { name(dst) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::bind(src, dst, mode))
}

/// # Safety
///
/// dst and attach_args as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtMount(server_fid: u32, dst: MtStr, mode: u32, attach_args: MtBuf) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(dst), Some(args)) = (unsafe { name(dst) }, unsafe { buf(attach_args.ptr, attach_args.len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::mount(server_fid, dst, mode, args))
}

/// # Safety
///
/// name as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtPostSrv(name: MtStr, server_end: u32) -> MtStatus {
    // SAFETY: per the caller.
    let Some(n) = (unsafe { self::name(name) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::post_srv(n, server_end))
}

/// # Safety
///
/// path and the output pointers as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWalk(path: MtStr, flags: u32, out_fid: *mut u32, out_qid: *mut MtQid) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(path), Some(fid), Some(qid)) = (unsafe { name(path) }, unsafe { out(out_fid) }, unsafe { out(out_qid) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::walk(path, flags) {
        Ok((f, q)) => {
            *fid = f;
            *qid = q;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_iounit as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtOpen(fid: u32, mode: u8, out_iounit: *mut u32) -> MtStatus {
    // SAFETY: per the caller.
    let Some(iounit) = (unsafe { out(out_iounit) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::open(fid, mode) {
        Ok(n) => {
            *iounit = n;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// name and the output pointers as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtCreate(
    dir_fid: u32,
    name: MtStr,
    mode: u8,
    kind: u8,
    out_fid: *mut u32,
    out_qid: *mut MtQid,
    out_iounit: *mut u32,
) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(n), Some(fid), Some(qid), Some(iounit)) =
        (unsafe { self::name(name) }, unsafe { out(out_fid) }, unsafe { out(out_qid) }, unsafe { out(out_iounit) })
    else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::create(dir_fid, n, mode, kind) {
        Ok((f, q, i)) => {
            *fid = f;
            *qid = q;
            *iounit = i;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out and out_read as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtRead(fid: u32, offset: u64, out: MtMutBuf, out_read: *mut usize) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(n)) = (unsafe { buf_mut(out.ptr, out.len) }, unsafe { self::out(out_read) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::read(fid, offset, b) {
        Ok(k) => {
            *n = k;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// in_ and out_written as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWrite(fid: u32, offset: u64, in_: MtBuf, out_written: *mut usize) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(n)) = (unsafe { buf(in_.ptr, in_.len) }, unsafe { out(out_written) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::write(fid, offset, b) {
        Ok(k) => {
            *n = k;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_stat and out_len as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtStat(fid: u32, out_stat: MtMutBuf, out_len: *mut usize) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(n)) = (unsafe { buf_mut(out_stat.ptr, out_stat.len) }, unsafe { out(out_len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::stat(fid, b, n))
}

/// # Safety
///
/// in_stat as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWstat(fid: u32, in_stat: MtBuf) -> MtStatus {
    // SAFETY: per the caller.
    let Some(b) = (unsafe { buf(in_stat.ptr, in_stat.len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::wstat(fid, b))
}

#[unsafe(no_mangle)]
pub extern "C" fn MtRemove(fid: u32) -> MtStatus {
    status(sys::remove(fid))
}

#[unsafe(no_mangle)]
pub extern "C" fn MtClunk(fid: u32) -> MtStatus {
    status(sys::clunk(fid))
}

/// # Safety
///
/// out_a and out_b as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtPipe(out_a: *mut u32, out_b: *mut u32, flags: u32) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(a), Some(b)) = (unsafe { out(out_a) }, unsafe { out(out_b) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::pipe(flags) {
        Ok((x, y)) => {
            *a = x;
            *b = y;
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtShutdown(fid: u32, how: u32) -> MtStatus {
    status(sys::shutdown(fid, how))
}

/// # Safety
///
/// path as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtSetCwd(path: MtStr) -> MtStatus {
    // SAFETY: per the caller.
    let Some(p) = (unsafe { name(path) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::set_cwd(p))
}

/// # Safety
///
/// out and out_len as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtGetCwd(out: MtMutBuf, out_len: *mut usize) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(n)) = (unsafe { buf_mut(out.ptr, out.len) }, unsafe { self::out(out_len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::get_cwd(b, n))
}

// Async submission, cancellation & completion (6A / 17A)

/// # Safety
///
/// out must stay writable and unused until the request completes in
/// MtWaitMany; out_tag as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtReadAsync(fid: u32, offset: u64, out: MtMutBuf, user_data: u64, out_tag: *mut u16) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(tag)) = (unsafe { buf_mut(out.ptr, out.len) }, unsafe { self::out(out_tag) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    // SAFETY: the caller keeps out for the kernel until completion.
    match unsafe { sys::read_async(fid, offset, b.as_mut_ptr(), b.len(), user_data) } {
        Ok(t) => {
            *tag = t;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// in_ and out_tag as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWriteAsync(fid: u32, offset: u64, in_: MtBuf, user_data: u64, out_tag: *mut u16) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(b), Some(tag)) = (unsafe { buf(in_.ptr, in_.len) }, unsafe { out(out_tag) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::write_async(fid, offset, b, user_data) {
        Ok(t) => {
            *tag = t;
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtFlush(old_tag: u16) -> MtStatus {
    status(sys::flush(old_tag))
}

/// # Safety
///
/// out_events must hold cap entries; out_count as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWaitMany(out_events: *mut MtCompletion, cap: u32, timeout_ns: u64, out_count: *mut u32) -> MtStatus {
    let len = cap as usize * size_of::<MtCompletion>();
    // SAFETY: per the caller.
    let (Some(_), Some(count)) = (unsafe { buf_mut(out_events as usize, len) }, unsafe { out(out_count) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    let events = if cap == 0 {
        &mut []
    } else {
        // SAFETY: checked above as cap entries of writable memory.
        unsafe { core::slice::from_raw_parts_mut(out_events, cap as usize) }
    };
    match sys::wait_many(events, timeout_ns) {
        Ok(n) => {
            *count = n as u32;
            MTOS_OK
        }
        Err(e) => e,
    }
}

// Processes, threads, handles & futexes (14A / 16A / 18A)

/// # Safety
///
/// startup and out_proc as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtCreateProcess(
    exe_fid: u32,
    startup: *const MtStartupInfo,
    ns_flags: u32,
    cap_mask: u32,
    out_proc: *mut u64,
) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(s), Some(h)) = (unsafe { startup.as_ref() }, unsafe { out(out_proc) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::create_process(exe_fid, s, ns_flags, cap_mask) {
        Ok(p) => {
            *h = p;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_exit_code as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWaitProcess(proc_: u64, timeout_ns: u64, out_exit_code: *mut i32) -> MtStatus {
    // SAFETY: per the caller.
    let Some(code) = (unsafe { out(out_exit_code) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::wait_process(proc_, timeout_ns) {
        Ok(c) => {
            *code = c;
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtExitProcess(exit_code: i32) -> ! {
    rt::exit_process(exit_code)
}

/// # Safety
///
/// entry must be fine to run with arg on a new thread; out_thread as
/// mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtCreateThread(
    entry: Option<tls::ThreadFn>,
    arg: *mut c_void,
    stack_size: usize,
    out_thread: *mut u64,
) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(entry), Some(h)) = (entry, unsafe { out(out_thread) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    // SAFETY: per the caller.
    match unsafe { tls::create_thread(entry, arg, stack_size) } {
        Ok(t) => {
            *h = t;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_exit_code as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtWaitThread(thread: u64, timeout_ns: u64, out_exit_code: *mut i32) -> MtStatus {
    // SAFETY: per the caller.
    let Some(code) = (unsafe { out(out_exit_code) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::wait_thread(thread, timeout_ns) {
        Ok(c) => {
            *code = c;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// Nothing may use the calling thread's stack or TLS after: the kernel
/// unmaps them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtExitThread(exit_code: i32) -> ! {
    // SAFETY: per the caller.
    unsafe { sys::exit_thread(exit_code) }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtCloseHandle(handle: u64) -> MtStatus {
    status(sys::close_handle(handle))
}

/// # Safety
///
/// tp must head a TLS block and TCB laid out for the calling thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtSetThreadPointer(tp: usize) -> MtStatus {
    // SAFETY: per the caller.
    status(unsafe { sys::set_thread_pointer(tp) })
}

#[unsafe(no_mangle)]
pub extern "C" fn MtWaitAddress(addr: *const u32, expected: u32, flags: u32, timeout_ns: u64) -> MtStatus {
    status(sys::wait_address(addr, expected, flags, timeout_ns))
}

#[unsafe(no_mangle)]
pub extern "C" fn MtWakeAddress(addr: *const u32, flags: u32, max_wake: u32) -> MtStatus {
    status(sys::wake_address(addr, flags, max_wake))
}

// Memory, sections & rings (13A / 14A)

/// # Safety
///
/// out_base as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtReserveRange(len: usize, align: usize, out_base: *mut *mut c_void) -> MtStatus {
    // SAFETY: per the caller.
    let Some(base) = (unsafe { out(out_base) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::reserve_range(len, align) {
        Ok(b) => {
            *base = b as *mut c_void;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_section as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtCreateSection(size: u64, prot: u32, backing_fid: u32, out_section: *mut u64) -> MtStatus {
    // SAFETY: per the caller.
    let Some(sec) = (unsafe { out(out_section) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::create_section(size, prot, backing_fid) {
        Ok(h) => {
            *sec = h;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_addr as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtMapView(
    section: u64,
    offset: u64,
    len: usize,
    prot: u32,
    desired_addr: *mut c_void,
    out_addr: *mut *mut c_void,
) -> MtStatus {
    // SAFETY: per the caller.
    let Some(addr) = (unsafe { out(out_addr) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::map_view(section, offset, len, prot, desired_addr as usize) {
        Ok(va) => {
            *addr = va as *mut c_void;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// Nothing may use addr..addr+len after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtUnmapView(addr: *mut c_void, len: usize) -> MtStatus {
    // SAFETY: per the caller.
    status(unsafe { sys::unmap_view(addr as usize, len) })
}

/// # Safety
///
/// Nothing may still use addr..addr+len in a way prot forbids.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtProtectView(addr: *mut c_void, len: usize, prot: u32) -> MtStatus {
    // SAFETY: per the caller.
    status(unsafe { sys::protect_view(addr as usize, len, prot) })
}

/// # Safety
///
/// out_addr and out_len as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtMapRing(section_id: u64, flags: u32, out_addr: *mut *mut c_void, out_len: *mut usize) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(addr), Some(len)) = (unsafe { out(out_addr) }, unsafe { out(out_len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::map_ring(section_id, flags) {
        Ok((va, n)) => {
            *addr = va as *mut c_void;
            *len = n;
            MTOS_OK
        }
        Err(e) => e,
    }
}

// Time, entropy & kernel drivers (9C)

/// # Safety
///
/// Each pointer null or as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtQueryTime(out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> MtStatus {
    let (mono, unix) = match sys::query_time() {
        Ok(t) => t,
        Err(e) => return e,
    };
    // SAFETY: per the caller.
    if let Some(p) = unsafe { out(out_mono_ns) } {
        *p = mono;
    }
    // SAFETY: per the caller.
    if let Some(p) = unsafe { out(out_unix_ns) } {
        *p = unix;
    }
    MTOS_OK
}

/// # Safety
///
/// out as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtGetRandom(out: MtMutBuf) -> MtStatus {
    // SAFETY: per the caller.
    let Some(b) = (unsafe { buf_mut(out.ptr, out.len) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    status(sys::get_random(b))
}

/// # Safety
///
/// cfg, ports and out_driver_id as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtLoadDriver(sys_fid: u32, cfg: MtBuf, ports: MtBuf, out_driver_id: *mut u32) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(c), Some(p), Some(id)) =
        (unsafe { buf(cfg.ptr, cfg.len) }, unsafe { buf(ports.ptr, ports.len) }, unsafe { out(out_driver_id) })
    else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::load_driver(sys_fid, c, p) {
        Ok(d) => {
            *id = d;
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtUnloadDriver(driver_id: u32, flags: u32) -> MtStatus {
    status(sys::unload_driver(driver_id, flags))
}

// Ring 3 driver hardware access (MTOS_CAP_HW_ACCESS, 32A)

/// # Safety
///
/// out_addr as mtos.h has it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtMapDevice(phys: u64, len: usize, out_addr: *mut *mut c_void) -> MtStatus {
    // SAFETY: per the caller.
    let Some(addr) = (unsafe { out(out_addr) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::map_device(phys, len) {
        Ok(va) => {
            *addr = va as *mut c_void;
            MTOS_OK
        }
        Err(e) => e,
    }
}

/// # Safety
///
/// out_addr and out_phys as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtAllocDma(
    len: usize,
    max_phys: u64,
    out_addr: *mut *mut c_void,
    out_phys: *mut u64,
) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(addr), Some(phys)) = (unsafe { out(out_addr) }, unsafe { out(out_phys) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match sys::alloc_dma(len, max_phys) {
        Ok((va, pa)) => {
            (*addr, *phys) = (va as *mut c_void, pa);
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtSyncDma(addr: *mut c_void, len: usize, to_device: u32) -> MtStatus {
    status(sys::sync_dma(addr as usize, len, to_device != 0))
}

// Loader (26B / 27A)

/// # Safety
///
/// name and out_module as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn LdrLoad(name: MtStr, out_module: *mut u64) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(n), Some(module)) = (unsafe { self::name(name) }, unsafe { out(out_module) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match ldr::load(n) {
        Ok(h) => {
            *module = h;
            MTOS_OK
        }
        Err(e) => e,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn LdrUnload(module: u64) -> MtStatus {
    status(ldr::unload(module))
}

/// # Safety
///
/// symbol and out_addr as mtos.h has them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn LdrGetSymbol(module: u64, symbol: MtStr, out_addr: *mut *mut c_void) -> MtStatus {
    // SAFETY: per the caller.
    let (Some(s), Some(addr)) = (unsafe { name(symbol) }, unsafe { out(out_addr) }) else {
        return MTOS_ERR_INVALID_ARG;
    };
    match ldr::symbol(module, s) {
        Ok(a) => {
            *addr = a as *mut c_void;
            MTOS_OK
        }
        Err(e) => e,
    }
}

// Heap & runtime (28A / 29A)

#[unsafe(no_mangle)]
pub extern "C" fn MtHeapAlloc(size: usize, align: usize) -> *mut c_void {
    heap::alloc(size, align) as *mut c_void
}

/// # Safety
///
/// ptr null, or from MtHeapAlloc or MtHeapRealloc with old_size and
/// align; on success it is no longer the caller's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtHeapRealloc(ptr: *mut c_void, old_size: usize, new_size: usize, align: usize) -> *mut c_void {
    // SAFETY: per the caller.
    unsafe { heap::realloc(ptr as *mut u8, old_size, new_size, align) as *mut c_void }
}

/// # Safety
///
/// ptr null, or from MtHeapAlloc or MtHeapRealloc with size and align,
/// and not used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtHeapFree(ptr: *mut c_void, size: usize, align: usize) {
    // SAFETY: per the caller.
    unsafe { heap::free(ptr as *mut u8, size, align) }
}

#[unsafe(no_mangle)]
pub extern "C" fn MtGetStartupInfo() -> *const MtStartupInfo {
    rt::startup()
}

/// # Safety
///
/// reason as mtos.h has it; a bad one is left out of the message.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MtAbort(code: MtStatus, reason: MtStr) -> ! {
    // SAFETY: per the caller.
    let r = unsafe { buf(reason.ptr, reason.len) }.unwrap_or(&[]);
    rt::abort(code, r)
}
