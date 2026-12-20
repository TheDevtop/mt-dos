// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! aarch64 CPU support at EL1: translation tables, the vector table,
//! GICv2, the generic timer, checked user copies and PSCI calls.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "aarch64")]
mod cpu;
#[cfg(target_arch = "aarch64")]
mod gic;
#[cfg(target_arch = "aarch64")]
pub mod paging;
#[cfg(target_arch = "aarch64")]
mod psci;
#[cfg(target_arch = "aarch64")]
mod trap;
#[cfg(target_arch = "aarch64")]
mod user;
#[cfg(target_arch = "aarch64")]
mod usertest;

#[cfg(target_arch = "aarch64")]
pub use cpu::{Aarch64, CPU, read_ttbr1};
#[cfg(target_arch = "aarch64")]
pub use gic::{DEVICE_SLOTS, HZ, mask as gic_mask, route as gic_route, version as gic_version};
#[cfg(target_arch = "aarch64")]
pub use psci::Psci;
#[cfg(target_arch = "aarch64")]
pub use user::{copy_from_user, copy_to_user};
#[cfg(target_arch = "aarch64")]
pub use usertest::{USER_UNDEF, user_test};

/// Installs the vector table and turns PAN on where the CPU has it; traps
/// go to mtoskrnl_hal_core::handlers(). Call once on the boot CPU,
/// interrupts disabled.
///
/// # Safety
/// The caller must be running at EL1 on the boot stack.
#[cfg(target_arch = "aarch64")]
pub unsafe fn init() {
    // SAFETY: forwarded from the caller.
    unsafe {
        trap::init();
        user::init();
    }
}

/// Starts the GIC on its mapped distributor and CPU interface.
///
/// # Safety
/// Once, on the boot CPU, after init, interrupts disabled; gicd and gicc
/// map the registers for good.
#[cfg(target_arch = "aarch64")]
pub unsafe fn gic_init(gicd: usize, gicc: usize) {
    // SAFETY: forwarded from the caller.
    unsafe { gic::init(gicd, gicc) }
}

/// Starts the virtual timer at HZ; returns the counter frequency in Hz.
///
/// # Safety
/// Once, on the boot CPU, after gic_init, interrupts disabled.
#[cfg(target_arch = "aarch64")]
pub unsafe fn init_timer() -> u64 {
    // SAFETY: forwarded from the caller.
    unsafe { gic::init_timer() }
}

/// Lets IRQs in; the GIC's priority mask (the IRQL) still decides which.
///
/// # Safety
/// The vector table, the GIC and the scheduler must be ready.
#[cfg(target_arch = "aarch64")]
pub unsafe fn enable_interrupts() {
    // SAFETY: the caller has everything in place for interrupts.
    unsafe { core::arch::asm!("msr daifclr, #2", options(nomem, nostack)) };
}
