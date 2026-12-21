// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed wrappers over the mtos.h v1 kernel traps. Outputs come back as
//! values; buffers go as (pointer, length) pairs, never NUL-terminated.
//! Calls that only touch the buffers they are given are safe; those that
//! change the caller's own mappings or threads are not.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "x86_64")]
#[path = "arch/amd64.rs"]
mod arch;
#[cfg(target_arch = "aarch64")]
#[path = "arch/aarch64.rs"]
mod arch;

use base_abi::*;

// MtGetRandom: the kernel fills at most this much a call.
const RANDOM_MAX: usize = 1024 * 1024;

const NO_QID: MtQid = MtQid { kind: 0, _pad: [0; 3], version: 0, path: 0 };

/// # Safety
///
/// As for arch::trap.
unsafe fn sys(nr: u32, a: [usize; 6]) -> Result<(), MtStatus> {
    // SAFETY: passed on from the caller.
    match unsafe { arch::trap(nr, a) } {
        MTOS_OK => Ok(()),
        e => Err(e),
    }
}

fn at<T>(p: &mut T) -> usize {
    p as *mut T as usize
}

pub fn bind(src: &[u8], dst: &[u8], mode: u32) -> Result<(), MtStatus> {
    // SAFETY: the kernel only reads src and dst.
    unsafe { sys(MTOS_SYS_BIND, [src.as_ptr() as usize, src.len(), dst.as_ptr() as usize, dst.len(), mode as usize, 0]) }
}

pub fn mount(fid: u32, dst: &[u8], mode: u32, args: &[u8]) -> Result<(), MtStatus> {
    let a = [fid as usize, dst.as_ptr() as usize, dst.len(), mode as usize, args.as_ptr() as usize, args.len()];
    // SAFETY: the kernel only reads dst and args.
    unsafe { sys(MTOS_SYS_MOUNT, a) }
}

pub fn post_srv(name: &[u8], fid: u32) -> Result<(), MtStatus> {
    // SAFETY: the kernel only reads name.
    unsafe { sys(MTOS_SYS_POST_SRV, [name.as_ptr() as usize, name.len(), fid as usize, 0, 0, 0]) }
}

pub fn walk(path: &[u8], flags: u32) -> Result<(u32, MtQid), MtStatus> {
    let (mut fid, mut qid) = (MTOS_INVALID_FID, NO_QID);
    let a = [path.as_ptr() as usize, path.len(), flags as usize, at(&mut fid), at(&mut qid), 0];
    // SAFETY: the kernel reads path and writes fid and qid.
    unsafe { sys(MTOS_SYS_WALK, a) }?;
    Ok((fid, qid))
}

pub fn open(fid: u32, mode: u8) -> Result<u32, MtStatus> {
    let mut iounit = 0u32;
    // SAFETY: the kernel writes iounit.
    unsafe { sys(MTOS_SYS_OPEN, [fid as usize, mode as usize, at(&mut iounit), 0, 0, 0]) }?;
    Ok(iounit)
}

pub fn create(dir: u32, name: &[u8], mode: u8, kind: u8) -> Result<(u32, MtQid, u32), MtStatus> {
    let (mut fid, mut qid, mut iounit) = (MTOS_INVALID_FID, NO_QID, 0u32);
    let mut args = MtCreateArgs {
        dir_fid: dir,
        mode,
        kind,
        _pad: 0,
        name: MtStr { ptr: name.as_ptr() as usize, len: name.len() },
        out_fid: at(&mut fid),
        out_qid: at(&mut qid),
        out_iounit: at(&mut iounit),
    };
    // SAFETY: the kernel reads args and name and writes the three outputs.
    unsafe { sys(MTOS_SYS_CREATE, [at(&mut args), 0, 0, 0, 0, 0]) }?;
    Ok((fid, qid, iounit))
}

pub fn read(fid: u32, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus> {
    let mut n = 0usize;
    let a = [fid as usize, offset as usize, buf.as_mut_ptr() as usize, buf.len(), at(&mut n), 0];
    // SAFETY: the kernel writes at most buf.len() bytes of buf, and n.
    unsafe { sys(MTOS_SYS_READ, a) }?;
    Ok(n)
}

pub fn write(fid: u32, offset: u64, buf: &[u8]) -> Result<usize, MtStatus> {
    let mut n = 0usize;
    let a = [fid as usize, offset as usize, buf.as_ptr() as usize, buf.len(), at(&mut n), 0];
    // SAFETY: the kernel reads buf and writes n.
    unsafe { sys(MTOS_SYS_WRITE, a) }?;
    Ok(n)
}

/// MtStat: *len is the stat's length whether or not out could hold it.
pub fn stat(fid: u32, out: &mut [u8], len: &mut usize) -> Result<(), MtStatus> {
    // SAFETY: the kernel writes at most out.len() bytes of out, and len.
    unsafe { sys(MTOS_SYS_STAT, [fid as usize, out.as_mut_ptr() as usize, out.len(), at(len), 0, 0]) }
}

pub fn wstat(fid: u32, stat: &[u8]) -> Result<(), MtStatus> {
    // SAFETY: the kernel only reads stat.
    unsafe { sys(MTOS_SYS_WSTAT, [fid as usize, stat.as_ptr() as usize, stat.len(), 0, 0, 0]) }
}

pub fn remove(fid: u32) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_REMOVE, [fid as usize, 0, 0, 0, 0, 0]) }
}

pub fn clunk(fid: u32) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_CLUNK, [fid as usize, 0, 0, 0, 0, 0]) }
}

pub fn pipe(flags: u32) -> Result<(u32, u32), MtStatus> {
    let (mut a, mut b) = (MTOS_INVALID_FID, MTOS_INVALID_FID);
    // SAFETY: the kernel writes a and b.
    unsafe { sys(MTOS_SYS_PIPE, [at(&mut a), at(&mut b), flags as usize, 0, 0, 0]) }?;
    Ok((a, b))
}

pub fn shutdown(fid: u32, how: u32) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_SHUTDOWN, [fid as usize, how as usize, 0, 0, 0, 0]) }
}

pub fn set_cwd(path: &[u8]) -> Result<(), MtStatus> {
    // SAFETY: the kernel only reads path.
    unsafe { sys(MTOS_SYS_SET_CWD, [path.as_ptr() as usize, path.len(), 0, 0, 0, 0]) }
}

/// MtGetCwd: *len is the cwd's length whether or not out could hold it.
pub fn get_cwd(out: &mut [u8], len: &mut usize) -> Result<(), MtStatus> {
    // SAFETY: the kernel writes at most out.len() bytes of out, and len.
    unsafe { sys(MTOS_SYS_GET_CWD, [out.as_mut_ptr() as usize, out.len(), at(len), 0, 0, 0]) }
}

/// MtReadAsync: returns the request's tag.
///
/// # Safety
///
/// buf..buf+len must stay writable and unused until the request's
/// completion comes back from wait_many: the kernel fills it then.
pub unsafe fn read_async(fid: u32, offset: u64, buf: *mut u8, len: usize, user_data: u64) -> Result<u16, MtStatus> {
    let mut tag = MTOS_NO_TAG;
    let a = [fid as usize, offset as usize, buf as usize, len, user_data as usize, at(&mut tag)];
    // SAFETY: the caller keeps buf for the kernel; it writes tag now.
    unsafe { sys(MTOS_SYS_READ_ASYNC, a) }?;
    Ok(tag)
}

/// MtWriteAsync: the kernel copies buf before returning the tag.
pub fn write_async(fid: u32, offset: u64, buf: &[u8], user_data: u64) -> Result<u16, MtStatus> {
    let mut tag = MTOS_NO_TAG;
    let a = [fid as usize, offset as usize, buf.as_ptr() as usize, buf.len(), user_data as usize, at(&mut tag)];
    // SAFETY: the kernel reads buf and writes tag.
    unsafe { sys(MTOS_SYS_WRITE_ASYNC, a) }?;
    Ok(tag)
}

pub fn flush(tag: u16) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_FLUSH, [tag as usize, 0, 0, 0, 0, 0]) }
}

/// MtWaitMany: the number of completions written to out.
pub fn wait_many(out: &mut [MtCompletion], timeout_ns: u64) -> Result<usize, MtStatus> {
    let mut n = 0u32;
    let a = [out.as_mut_ptr() as usize, out.len(), timeout_ns as usize, at(&mut n), 0, 0];
    // SAFETY: the kernel writes at most out.len() completions, and n; the
    // buffers of async reads it fills were given up by read_async's callers.
    unsafe { sys(MTOS_SYS_WAIT_MANY, a) }?;
    Ok(n as usize)
}

/// MtCreateProcess: the kernel deep-copies startup and what it points to.
pub fn create_process(exe_fid: u32, startup: &MtStartupInfo, ns_flags: u32, cap_mask: u32) -> Result<u64, MtStatus> {
    let mut h = 0u64;
    let a = [exe_fid as usize, startup as *const _ as usize, ns_flags as usize, cap_mask as usize, at(&mut h), 0];
    // SAFETY: the kernel reads startup and its argv and cwd, and writes h.
    unsafe { sys(MTOS_SYS_CREATE_PROCESS, a) }?;
    Ok(h)
}

pub fn wait_process(h: u64, timeout_ns: u64) -> Result<i32, MtStatus> {
    let mut code = 0i32;
    // SAFETY: the kernel writes code.
    unsafe { sys(MTOS_SYS_WAIT_PROCESS, [h as usize, timeout_ns as usize, at(&mut code), 0, 0, 0]) }?;
    Ok(code)
}

/// The raw exit trap: no destructors run (28A).
pub fn exit_process(code: i32) -> ! {
    // SAFETY: no memory is passed, and the call does not return.
    let _ = unsafe { arch::trap(MTOS_SYS_EXIT_PROCESS, [code as usize, 0, 0, 0, 0, 0]) };
    unreachable!("mtdll: exit_process returned")
}

/// MtCreateThread: a thread starting at entry with arg as its one
/// argument, on a new stack of stack_size bytes (0: the default).
///
/// # Safety
///
/// entry must be code that is fine to run on its own stack with arg.
pub unsafe fn create_thread(entry: usize, arg: usize, stack_size: usize) -> Result<u64, MtStatus> {
    let mut h = 0u64;
    // SAFETY: entry and arg are the caller's to vouch for; the kernel
    // writes h.
    unsafe { sys(MTOS_SYS_CREATE_THREAD, [entry, arg, stack_size, at(&mut h), 0, 0]) }?;
    Ok(h)
}

pub fn wait_thread(h: u64, timeout_ns: u64) -> Result<i32, MtStatus> {
    let mut code = 0i32;
    // SAFETY: the kernel writes code.
    unsafe { sys(MTOS_SYS_WAIT_THREAD, [h as usize, timeout_ns as usize, at(&mut code), 0, 0, 0]) }?;
    Ok(code)
}

/// Ends the calling thread; the kernel unmaps its stack after.
///
/// # Safety
///
/// Nothing else may still use the thread's stack, its TLS included.
pub unsafe fn exit_thread(code: i32) -> ! {
    // SAFETY: the caller gives up the stack; the call does not return.
    let _ = unsafe { arch::trap(MTOS_SYS_EXIT_THREAD, [code as usize, 0, 0, 0, 0, 0]) };
    unreachable!("mtdll: exit_thread returned")
}

pub fn close_handle(h: u64) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_CLOSE_HANDLE, [h as usize, 0, 0, 0, 0, 0]) }
}

/// # Safety
///
/// tp must point at a TLS block and TCB laid out for this thread.
pub unsafe fn set_thread_pointer(tp: usize) -> Result<(), MtStatus> {
    // SAFETY: the caller vouches for tp.
    unsafe { sys(MTOS_SYS_SET_THREAD_POINTER, [tp, 0, 0, 0, 0, 0]) }
}

/// Sleeps while *addr == expected; the kernel reads addr itself and
/// fails a bad one with MTOS_ERR_ACCESS.
pub fn wait_address(addr: *const u32, expected: u32, flags: u32, timeout_ns: u64) -> Result<(), MtStatus> {
    // SAFETY: the kernel only reads addr, through its fault fixup.
    unsafe { sys(MTOS_SYS_WAIT_ADDRESS, [addr as usize, expected as usize, flags as usize, timeout_ns as usize, 0, 0]) }
}

pub fn wake_address(addr: *const u32, flags: u32, max_wake: u32) -> Result<(), MtStatus> {
    // SAFETY: addr is only a key; nothing is read or written.
    unsafe { sys(MTOS_SYS_WAKE_ADDRESS, [addr as usize, flags as usize, max_wake as usize, 0, 0, 0]) }
}

/// Reserves address space without memory: mapped later at desired_addr.
pub fn reserve_range(len: usize, align: usize) -> Result<usize, MtStatus> {
    let mut base = 0usize;
    // SAFETY: the kernel writes base; nothing mapped changes.
    unsafe { sys(MTOS_SYS_RESERVE_RANGE, [len, align, at(&mut base), 0, 0, 0]) }?;
    Ok(base)
}

pub fn create_section(size: u64, prot: u32, backing_fid: u32) -> Result<u64, MtStatus> {
    let mut h = 0u64;
    // SAFETY: the kernel writes h.
    unsafe { sys(MTOS_SYS_CREATE_SECTION, [size as usize, prot as usize, backing_fid as usize, at(&mut h), 0, 0]) }?;
    Ok(h)
}

/// MtMapView: desired 0 means anywhere. The kernel maps only over
/// reserved or unused space, never over another view.
pub fn map_view(section: u64, offset: u64, len: usize, prot: u32, desired: usize) -> Result<usize, MtStatus> {
    let mut va = 0usize;
    let a = [section as usize, offset as usize, len, prot as usize, desired, at(&mut va)];
    // SAFETY: the kernel writes va and maps only where nothing is.
    unsafe { sys(MTOS_SYS_MAP_VIEW, a) }?;
    Ok(va)
}

/// # Safety
///
/// Nothing may use addr..addr+len after: it is gone.
pub unsafe fn unmap_view(addr: usize, len: usize) -> Result<(), MtStatus> {
    // SAFETY: the caller gives the range up.
    unsafe { sys(MTOS_SYS_UNMAP_VIEW, [addr, len, 0, 0, 0, 0]) }
}

/// # Safety
///
/// Nothing may still use addr..addr+len in a way prot no longer allows.
pub unsafe fn protect_view(addr: usize, len: usize, prot: u32) -> Result<(), MtStatus> {
    // SAFETY: the caller vouches for the range's users.
    unsafe { sys(MTOS_SYS_PROTECT_VIEW, [addr, len, prot as usize, 0, 0, 0]) }
}

/// MtMapRing: (address, length) of the mapping.
pub fn map_ring(id: u64, flags: u32) -> Result<(usize, usize), MtStatus> {
    let (mut va, mut len) = (0usize, 0usize);
    // SAFETY: the kernel writes va and len and maps where nothing is.
    unsafe { sys(MTOS_SYS_MAP_RING, [id as usize, flags as usize, at(&mut va), at(&mut len), 0, 0]) }?;
    Ok((va, len))
}

/// MtQueryTime: (monotonic ns, unix ns).
pub fn query_time() -> Result<(u64, u64), MtStatus> {
    let (mut mono, mut unix) = (0u64, 0u64);
    // SAFETY: the kernel writes mono and unix.
    unsafe { sys(MTOS_SYS_QUERY_TIME, [at(&mut mono), at(&mut unix), 0, 0, 0, 0]) }?;
    Ok((mono, unix))
}

pub fn get_random(out: &mut [u8]) -> Result<(), MtStatus> {
    for c in out.chunks_mut(RANDOM_MAX) {
        // SAFETY: the kernel writes c.len() bytes of c.
        unsafe { sys(MTOS_SYS_GET_RANDOM, [c.as_mut_ptr() as usize, c.len(), 0, 0, 0, 0]) }?;
    }
    Ok(())
}

/// MtLoadDriver: ports are the driver's little-endian u16 I/O ports.
pub fn load_driver(fid: u32, cfg: &[u8], ports: &[u8]) -> Result<u32, MtStatus> {
    let mut id = 0u32;
    let a = [fid as usize, cfg.as_ptr() as usize, cfg.len(), ports.as_ptr() as usize, ports.len(), at(&mut id)];
    // SAFETY: the kernel reads cfg and ports and writes id.
    unsafe { sys(MTOS_SYS_LOAD_DRIVER, a) }?;
    Ok(id)
}

pub fn unload_driver(id: u32, flags: u32) -> Result<(), MtStatus> {
    // SAFETY: no memory is passed.
    unsafe { sys(MTOS_SYS_UNLOAD_DRIVER, [id as usize, flags as usize, 0, 0, 0, 0]) }
}

/// MtMapDevice: the device registers at phys, mapped where nothing is.
pub fn map_device(phys: u64, len: usize) -> Result<usize, MtStatus> {
    let mut va = 0usize;
    // SAFETY: the kernel writes va and maps only where nothing is.
    unsafe { sys(MTOS_SYS_MAP_DEVICE, [phys as usize, len, at(&mut va), 0, 0, 0]) }?;
    Ok(va)
}

/// MtAllocDma: (address, physical address).
pub fn alloc_dma(len: usize, max_phys: u64) -> Result<(usize, u64), MtStatus> {
    let (mut va, mut pa) = (0usize, 0u64);
    // SAFETY: the kernel writes va and pa and maps only where nothing is.
    unsafe { sys(MTOS_SYS_ALLOC_DMA, [len, max_phys as usize, at(&mut va), at(&mut pa), 0, 0]) }?;
    Ok((va, pa))
}

/// MtSyncDma: the kernel checks the range is DMA memory of the caller's.
pub fn sync_dma(addr: usize, len: usize, to_device: bool) -> Result<(), MtStatus> {
    // SAFETY: cache maintenance changes no memory the caller sees.
    unsafe { sys(MTOS_SYS_SYNC_DMA, [addr, len, to_device as usize, 0, 0, 0]) }
}
