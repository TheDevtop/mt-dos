// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! aarch64 CPU support. Compile-checked in M1; completed in M2.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "aarch64")]
mod imp {
    use core::arch::asm;

    pub fn current_el() -> u8 {
        let v: u64;
        // SAFETY: reading CurrentEL has no side effects.
        unsafe { asm!("mrs {}, CurrentEL", out(reg) v, options(nomem, nostack, preserves_flags)) };
        (v >> 2 & 3) as u8
    }

    /// # Safety
    /// Only for the user thread running on this CPU.
    pub unsafe fn set_user_tp(tp: u64) {
        // SAFETY: TPIDR_EL0 is the user thread pointer; the caller owns it.
        unsafe { asm!("msr tpidr_el0, {}", in(reg) tp, options(nomem, nostack, preserves_flags)) };
    }

    pub fn flush_tlb_all() {
        // SAFETY: invalidating TLB entries never makes a mapping more permissive.
        unsafe { asm!("dsb ishst", "tlbi vmalle1", "dsb ish", "isb", options(nostack, preserves_flags)) };
    }

    pub fn halt() {
        // SAFETY: wfe only waits for an event.
        unsafe { asm!("wfe", options(nomem, nostack, preserves_flags)) };
    }
}

#[cfg(target_arch = "aarch64")]
pub use imp::*;
