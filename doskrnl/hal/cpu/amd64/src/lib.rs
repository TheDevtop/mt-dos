// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "x86_64")]
mod apic;
#[cfg(target_arch = "x86_64")]
mod cpu;
#[cfg(target_arch = "x86_64")]
mod ioapic;
#[cfg(target_arch = "x86_64")]
pub mod paging;
#[cfg(target_arch = "x86_64")]
mod syscall;
#[cfg(target_arch = "x86_64")]
mod trap;
#[cfg(target_arch = "x86_64")]
mod user;

#[cfg(target_arch = "x86_64")]
pub use apic::{HZ, VEC_DEVICE, VEC_DISPATCH, VEC_TIMER};
#[cfg(target_arch = "x86_64")]
pub use cpu::{Amd64, CPU, read_cr3, set_fs_base, write_cr3};
#[cfg(target_arch = "x86_64")]
pub use ioapic::{ioapic_init, ioapic_mask, ioapic_route};
#[cfg(target_arch = "x86_64")]
pub use syscall::{SyscallFrame, set_kernel_stack, set_syscall_handler};
#[cfg(target_arch = "x86_64")]
pub use trap::{TrapFrame, read_cr2, set_irq_handler, set_trap_handler};
#[cfg(target_arch = "x86_64")]
pub use user::{copy_from_user, copy_to_user};

/// Loads the GDT, TSS and IDT, enables SMEP/SMAP where the CPU has them, and
/// arms SYSCALL. Call once on the boot CPU, interrupts disabled.
///
/// # Safety
/// The caller must be running in Ring 0 on the boot stack with no other
/// code relying on the firmware's descriptor tables.
#[cfg(target_arch = "x86_64")]
pub unsafe fn init() {
    // SAFETY: forwarded from the caller.
    unsafe {
        trap::init();
        user::init();
        syscall::init();
    }
}

/// Masks the legacy PICs and starts the x2APIC timer at HZ, calibrated
/// against the PIT; returns the TSC frequency in Hz.
///
/// # Safety
/// Once, on the boot CPU, after init, with interrupts still disabled.
#[cfg(target_arch = "x86_64")]
pub unsafe fn init_timer() -> Result<u64, base_abi::DosStatus> {
    // SAFETY: forwarded from the caller.
    unsafe { apic::init() }
}

/// Lets interrupts in; CR8 (the IRQL) still decides which.
///
/// # Safety
/// The IDT, the interrupt handler and the LAPIC must be ready.
#[cfg(target_arch = "x86_64")]
pub unsafe fn enable_interrupts() {
    // SAFETY: the caller has everything in place for interrupts.
    unsafe { core::arch::asm!("sti", options(nomem, nostack)) };
}
