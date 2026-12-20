// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The hardware as mtoskrnl-ex sees it: the CPU crate, firmware tables
//! and platform of the architecture being built, behind the same names on
//! each, so nothing above the HAL picks an architecture.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(target_arch = "x86_64")]
#[path = "amd64.rs"]
mod arch;
#[cfg(target_arch = "aarch64")]
#[path = "aarch64.rs"]
mod arch;

pub use arch::*;

use base_bootabi::BootInfo;
use mtoskrnl_hal_core::{EarlyConsole, HalCpuCore, set_cpu};
use mtoskrnl_hal_plat_vm::Console;

static CPU_REF: &dyn HalCpuCore = &arch::CPU;
static mut CONSOLE: Option<Console> = None;

/// Registers the CPU and starts the console BootInfo names: the kernel's
/// first step.
///
/// # Safety
/// Once, before anything else runs; info must come from the bootloader.
pub unsafe fn early(info: &BootInfo) -> Option<&'static dyn EarlyConsole> {
    set_cpu(&CPU_REF);
    // SAFETY: nothing reads CONSOLE before this single write (caller), and
    // the bootloader mapped any MMIO UART it names.
    unsafe { *(&raw mut CONSOLE) = Console::from_boot(info, CPU_REF) };
    console()
}

/// The console early started, for good: also the panic path's.
pub fn console() -> Option<&'static dyn EarlyConsole> {
    // SAFETY: CONSOLE is written once, by early, before any reader runs.
    unsafe { (*(&raw const CONSOLE)).as_ref().map(Console::get) }
}
