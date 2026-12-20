// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Static TLS (27A) for the exe and its startup DLLs, and the threads
//! that get it. Each thread's TLS block and TCB sit at the top of its own
//! stack, so the kernel's unmapping of the stack frees them too.
//!
//! amd64 is TLS variant II: the thread pointer (FS.base) points at a TCB
//! whose first word is the pointer itself, and module blocks lie below
//! it. aarch64 is variant I: TPIDR_EL0 points at a 16-byte TCB and the
//! blocks follow it.

use core::ffi::c_void;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_NO_MEM, MtStatus};
use mtdll_sys as sys;

use crate::{Mutex, PAGE, heap};

const MODULES: usize = 16;
const TCB: usize = 16;

#[derive(Clone, Copy)]
struct Block {
    template: usize,
    filesz: usize,
    memsz: usize,
    // From the thread pointer.
    off: isize,
}

struct Layout {
    blocks: [Block; MODULES],
    n: usize,
    // Bytes on the blocks' side of the thread pointer (aarch64: with the TCB).
    size: usize,
    align: usize,
}

const NO_BLOCK: Block = Block { template: 0, filesz: 0, memsz: 0, off: 0 };

#[cfg(target_arch = "x86_64")]
static LAYOUT: Mutex<Layout> = Mutex::new(Layout { blocks: [NO_BLOCK; MODULES], n: 0, size: 0, align: TCB });
#[cfg(target_arch = "aarch64")]
static LAYOUT: Mutex<Layout> = Mutex::new(Layout { blocks: [NO_BLOCK; MODULES], n: 0, size: TCB, align: TCB });

/// Adds a module's PT_TLS to every thread's static TLS, before any thread
/// has it: returns the block's offset from the thread pointer.
pub fn add(template: usize, filesz: usize, memsz: usize, align: usize) -> Result<isize, MtStatus> {
    let align = align.max(1);
    if !align.is_power_of_two() || align > PAGE || filesz > memsz {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let mut l = LAYOUT.lock();
    if l.n == MODULES {
        return Err(MTOS_ERR_NO_MEM);
    }
    let (size, off) = place(l.size, memsz, align).ok_or(MTOS_ERR_NO_MEM)?;
    let n = l.n;
    l.blocks[n] = Block { template, filesz, memsz, off };
    l.n += 1;
    l.size = size;
    l.align = l.align.max(align);
    Ok(off)
}

/// (new size, the block's offset from the thread pointer).
#[cfg(target_arch = "x86_64")]
fn place(size: usize, memsz: usize, align: usize) -> Option<(usize, isize)> {
    let end = size.checked_add(memsz)?.checked_next_multiple_of(align)?;
    Some((end, -isize::try_from(end).ok()?))
}

#[cfg(target_arch = "aarch64")]
fn place(size: usize, memsz: usize, align: usize) -> Option<(usize, isize)> {
    let start = size.checked_next_multiple_of(align)?;
    Some((start.checked_add(memsz)?, isize::try_from(start).ok()?))
}

/// The bytes a thread needs for its TLS area, slack for alignment
/// included. Called from the thread entry stubs.
pub extern "C" fn size() -> usize {
    let l = LAYOUT.lock();
    #[cfg(target_arch = "x86_64")]
    let n = l.size + TCB;
    #[cfg(target_arch = "aarch64")]
    let n = l.size;
    (n + l.align).next_multiple_of(16)
}

/// Lays out the calling thread's TLS in area and points the thread
/// pointer at it.
///
/// # Safety
///
/// area..area+size() must be unused memory of the calling thread's that
/// lives as long as the thread.
pub unsafe fn init(area: usize) {
    let l = LAYOUT.lock();
    #[cfg(target_arch = "x86_64")]
    let tp = (area + l.size).next_multiple_of(l.align);
    #[cfg(target_arch = "aarch64")]
    let tp = area.next_multiple_of(l.align);
    // SAFETY: the TCB is inside area (size() left room for it).
    unsafe { core::ptr::write_bytes(tp as *mut u8, 0, TCB) };
    // SAFETY: as above; the self pointer is what %fs:0 loads.
    #[cfg(target_arch = "x86_64")]
    unsafe { (tp as *mut usize).write(tp) };
    for b in &l.blocks[..l.n] {
        let dst = tp.wrapping_add_signed(b.off) as *mut u8;
        // SAFETY: the block is inside area, and the template is mapped
        // read-only in its module for the life of the process.
        unsafe {
            core::ptr::copy_nonoverlapping(b.template as *const u8, dst, b.filesz);
            core::ptr::write_bytes(dst.add(b.filesz), 0, b.memsz - b.filesz);
        }
    }
    drop(l);
    // SAFETY: tp heads the TLS just laid out for this thread.
    if let Err(e) = unsafe { sys::set_thread_pointer(tp) } {
        crate::abort(e, b"mtos.dll: thread pointer");
    }
}

pub type ThreadFn = unsafe extern "C" fn(*mut c_void);

struct Start {
    entry: ThreadFn,
    arg: *mut c_void,
}

/// MtCreateThread: runs entry(arg) on a new thread with its own TLS;
/// when entry returns, the thread exits with 0.
///
/// # Safety
///
/// entry must be fine to call with arg on another thread.
pub unsafe fn create_thread(entry: ThreadFn, arg: *mut c_void, stack_size: usize) -> Result<u64, MtStatus> {
    let (n, a) = (size_of::<Start>(), align_of::<Start>());
    let p = heap::alloc(n, a) as *mut Start;
    if p.is_null() {
        return Err(MTOS_ERR_NO_MEM);
    }
    // SAFETY: p is a fresh allocation for one Start.
    unsafe { p.write(Start { entry, arg }) };
    // SAFETY: thread_start sets up the new thread and passes p on.
    let r = unsafe { sys::create_thread(thread_start as *const () as usize, p as usize, stack_size) };
    if r.is_err() {
        // SAFETY: no thread got p.
        unsafe { heap::free(p as *mut u8, n, a) };
    }
    r
}

// The kernel starts the thread here with the Start in the first argument
// register; this takes size() bytes off the top of the stack for TLS.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn thread_start() -> ! {
    core::arch::naked_asm!(
        "mov r12, rdi",
        "and rsp, -16",
        "call {size}",
        "sub rsp, rax",
        "and rsp, -16",
        "mov rdi, r12",
        "mov rsi, rsp",
        "call {main}",
        "ud2",
        size = sym size,
        main = sym thread_main,
    )
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn thread_start() -> ! {
    core::arch::naked_asm!(
        "mov x19, x0",
        "bl {size}",
        "mov x9, sp",
        "sub x9, x9, x0",
        "and x9, x9, #0xfffffffffffffff0",
        "mov sp, x9",
        "mov x0, x19",
        "mov x1, sp",
        "bl {main}",
        "brk #0",
        size = sym size,
        main = sym thread_main,
    )
}

unsafe extern "C" fn thread_main(start: *mut Start, area: usize) -> ! {
    // SAFETY: thread_start gave this thread's stack top as area.
    unsafe { init(area) };
    // SAFETY: create_thread allocated start for this thread alone.
    let s = unsafe { start.read() };
    // SAFETY: as above; s is a copy.
    unsafe { heap::free(start as *mut u8, size_of::<Start>(), align_of::<Start>()) };
    // SAFETY: create_thread's caller vouched for entry and arg.
    unsafe { (s.entry)(s.arg) };
    // SAFETY: entry has returned: nothing uses the stack any more.
    unsafe { sys::exit_thread(0) }
}
