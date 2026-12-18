// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "x86_64")]
mod cpu;
#[cfg(target_arch = "x86_64")]
pub mod paging;
#[cfg(target_arch = "x86_64")]
mod syscall;
#[cfg(target_arch = "x86_64")]
mod trap;
#[cfg(target_arch = "x86_64")]
mod user;

#[cfg(target_arch = "x86_64")]
pub use cpu::{Amd64, CPU, read_cr3, set_fs_base, write_cr3};
#[cfg(target_arch = "x86_64")]
pub use syscall::{SyscallFrame, set_kernel_stack, set_syscall_handler};
#[cfg(target_arch = "x86_64")]
pub use trap::{TrapFrame, read_cr2, set_trap_handler};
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
