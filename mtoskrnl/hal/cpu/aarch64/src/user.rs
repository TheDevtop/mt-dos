// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::{asm, global_asm};

use base_abi::{MTOS_ERR_ACCESS, MtStatus};
use mtoskrnl_hal_core::{VirtAddr, user_range_ok};

use crate::trap::TrapFrame;

// mtos_copy_{from,to}_user(dst, src, len) -> 0, or 1 if the copy faulted.
// The user side goes through ldtrb/sttrb, which the MMU checks as EL0
// accesses whatever PAN says; a data abort on either is redirected to the
// fixup by fixup().
global_asm!(
    ".global mtos_copy_from_user",
    "mtos_copy_from_user:",
    "cbz x2, 2f",
    "1:",
    ".global mtos_copy_from_user_insn",
    "mtos_copy_from_user_insn:",
    "ldtrb w3, [x1]",
    "strb w3, [x0], #1",
    "add x1, x1, #1",
    "subs x2, x2, #1",
    "b.ne 1b",
    "2:",
    "mov x0, #0",
    "ret",
    ".global mtos_copy_to_user",
    "mtos_copy_to_user:",
    "cbz x2, 2f",
    "1:",
    "ldrb w3, [x1], #1",
    ".global mtos_copy_to_user_insn",
    "mtos_copy_to_user_insn:",
    "sttrb w3, [x0]",
    "add x0, x0, #1",
    "subs x2, x2, #1",
    "b.ne 1b",
    "2:",
    "mov x0, #0",
    "ret",
    ".global mtos_copy_user_fixup",
    "mtos_copy_user_fixup:",
    "mov x0, #1",
    "ret",
);

unsafe extern "C" {
    fn mtos_copy_from_user(dst: *mut u8, src: *const u8, len: usize) -> u64;
    fn mtos_copy_to_user(dst: *mut u8, src: *const u8, len: usize) -> u64;
    fn mtos_copy_from_user_insn();
    fn mtos_copy_to_user_insn();
    fn mtos_copy_user_fixup();
}

/// Turns PAN on where the CPU has it (ARMv8.1; not the Pi 4's A72), and
/// has every exception to EL1 set it, so only the copies below reach
/// user memory.
///
/// # Safety
/// EL1, called once from crate::init.
pub unsafe fn init() {
    let mmfr1: u64;
    // SAFETY: reading an ID register has no side effects.
    unsafe { asm!("mrs {}, id_aa64mmfr1_el1", out(reg) mmfr1, options(nomem, nostack, preserves_flags)) };
    if mmfr1 >> 20 & 0xF == 0 {
        return;
    }
    // SAFETY: PAN exists; the kernel touches user memory only through
    // ldtrb/sttrb, which PAN does not affect. SCTLR_EL1.SPAN (bit 23)
    // clear sets PAN on each exception to EL1. 0xd500419f is msr pan, #1.
    unsafe {
        asm!(
            "mrs {t}, sctlr_el1",
            "bic {t}, {t}, #(1 << 23)",
            "msr sctlr_el1, {t}",
            ".inst 0xd500419f",
            "isb",
            t = out(reg) _,
            options(nostack, preserves_flags),
        )
    };
}

/// Called for every EL1 data abort; true if it was a user copy and has
/// been redirected to return failure.
pub fn fixup(f: &mut TrapFrame) -> bool {
    let insn = [mtos_copy_from_user_insn as *const () as u64, mtos_copy_to_user_insn as *const () as u64];
    if !insn.contains(&f.elr) {
        return false;
    }
    f.elr = mtos_copy_user_fixup as *const () as u64;
    true
}

pub fn copy_from_user(dst: &mut [u8], user_va: VirtAddr) -> Result<(), MtStatus> {
    if !user_range_ok(user_va, dst.len()) {
        return Err(MTOS_ERR_ACCESS);
    }
    // SAFETY: the kernel side is a live slice owned by the caller; the user
    // side was range-checked to the lower half, and a fault there lands in
    // the fixup instead of faulting the kernel.
    if unsafe { mtos_copy_from_user(dst.as_mut_ptr(), user_va.0 as *const u8, dst.len()) } != 0 {
        return Err(MTOS_ERR_ACCESS);
    }
    Ok(())
}

pub fn copy_to_user(user_va: VirtAddr, src: &[u8]) -> Result<(), MtStatus> {
    if !user_range_ok(user_va, src.len()) {
        return Err(MTOS_ERR_ACCESS);
    }
    // SAFETY: as copy_from_user.
    if unsafe { mtos_copy_to_user(user_va.0 as *mut u8, src.as_ptr(), src.len()) } != 0 {
        return Err(MTOS_ERR_ACCESS);
    }
    Ok(())
}
