// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, Ordering};

use base_abi::{DOS_ERR_ACCESS, DosStatus};
use doskrnl_hal_core::{VirtAddr, user_range_ok};

use crate::cpu::{CR4_SMAP, CR4_SMEP, has_feature, read_cr4, write_cr4};
use crate::trap::TrapFrame;

static SMAP: AtomicBool = AtomicBool::new(false);

// mtdos_copy_user(dst, src, len) -> 0, or 1 if the copy faulted. A page
// fault on the rep movsb is redirected to the fixup label by fixup().
global_asm!(
    ".global mtdos_copy_user",
    "mtdos_copy_user:",
    "mov rcx, rdx",
    ".global mtdos_copy_user_insn",
    "mtdos_copy_user_insn:",
    "rep movsb",
    "xor eax, eax",
    "ret",
    ".global mtdos_copy_user_fixup",
    "mtdos_copy_user_fixup:",
    "mov eax, 1",
    "ret",
);

unsafe extern "C" {
    fn mtdos_copy_user(dst: *mut u8, src: *const u8, len: usize) -> u64;
    fn mtdos_copy_user_insn();
    fn mtdos_copy_user_fixup();
}

/// # Safety
/// Ring 0, called once from crate::init.
pub unsafe fn init() {
    let mut cr4 = read_cr4();
    if has_feature(7, 1, 7) {
        cr4 |= CR4_SMEP;
    }
    if has_feature(7, 1, 20) {
        cr4 |= CR4_SMAP;
        SMAP.store(true, Ordering::Relaxed);
    }
    // SAFETY: only bits the CPU reports are set, and the kernel never runs
    // from or touches user pages outside copy_user.
    unsafe { write_cr4(cr4) };
}

/// Called for every page fault; true if it was a user copy and has been
/// redirected to return failure.
pub fn fixup(f: &mut TrapFrame) -> bool {
    if f.rip != mtdos_copy_user_insn as *const () as u64 {
        return false;
    }
    f.rip = mtdos_copy_user_fixup as *const () as u64;
    true
}

fn copy(dst: *mut u8, src: *const u8, len: usize) -> Result<(), DosStatus> {
    if len == 0 {
        return Ok(());
    }
    let smap = SMAP.load(Ordering::Relaxed);
    let flags: u64;
    // SAFETY: reading RFLAGS has no side effects.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    let had_ac = flags & 1 << 18 != 0;
    if smap {
        // SAFETY: SMAP exists; stac only opens user pages to this copy.
        unsafe { asm!("stac", options(nomem, nostack)) };
    }
    // SAFETY: the kernel side is a live slice owned by the caller; the user
    // side was range-checked to the lower half, and a fault there lands in
    // the fixup instead of faulting the kernel.
    let r = unsafe { mtdos_copy_user(dst, src, len) };
    if smap && !had_ac {
        // SAFETY: restores the AC state the caller had.
        unsafe { asm!("clac", options(nomem, nostack)) };
    }
    if r != 0 {
        return Err(DOS_ERR_ACCESS);
    }
    Ok(())
}

pub fn copy_from_user(dst: &mut [u8], user_va: VirtAddr) -> Result<(), DosStatus> {
    if !user_range_ok(user_va, dst.len()) {
        return Err(DOS_ERR_ACCESS);
    }
    copy(dst.as_mut_ptr(), user_va.0 as *const u8, dst.len())
}

pub fn copy_to_user(user_va: VirtAddr, src: &[u8]) -> Result<(), DosStatus> {
    if !user_range_ok(user_va, src.len()) {
        return Err(DOS_ERR_ACCESS);
    }
    copy(user_va.0 as *mut u8, src.as_ptr(), src.len())
}
