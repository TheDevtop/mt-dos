// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The hardware as mtoskrnl-ex sees it: the CPU crate, firmware tables
//! and platform of the architecture being built, behind the same names on
//! each, so nothing above the HAL picks an architecture.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

#[cfg(target_arch = "x86_64")]
#[path = "amd64.rs"]
mod arch;
#[cfg(target_arch = "aarch64")]
#[path = "aarch64.rs"]
mod arch;

pub use arch::*;

mod fb;

use base_bootabi::{BootInfo, MMIO_BASE};
use mtoskrnl_hal_core::{EarlyConsole, HalCpuCore, Irql, SpinLock, set_cpu};

static CPU_REF: &dyn HalCpuCore = &arch::CPU;
static mut CONSOLE: Option<Console> = None;

// Output goes to the UART and the screen, input comes from the UART. The
// UART is lock-free; the screen's lock is held one byte at a time, so a
// long write never keeps interrupts masked.
struct Console {
    uart: Option<&'static dyn EarlyConsole>,
    screen: Option<SpinLock<fb::Screen>>,
}

impl EarlyConsole for Console {
    fn write_byte(&self, b: u8) {
        if let Some(u) = self.uart {
            u.write_byte(b);
        }
        if let Some(s) = &self.screen {
            s.lock().write_byte(b);
        }
    }

    fn try_read_byte(&self) -> Option<u8> {
        self.uart?.try_read_byte()
    }
}

/// Registers the CPU and starts the console on the UART and framebuffer
/// BootInfo names: the kernel's first step.
///
/// # Safety
/// Once, before anything else runs; info must come from the bootloader.
pub unsafe fn early(info: &BootInfo) -> Option<&'static dyn EarlyConsole> {
    set_cpu(&CPU_REF);
    // SAFETY: once, first (caller); the bootloader mapped any MMIO UART it
    // names.
    let uart = unsafe { arch::uart(info) };
    let f = &info.framebuffer;
    // SAFETY: the bootloader mapped the framebuffer at MMIO_BASE + phys,
    // and only this console draws on it once the kernel runs.
    let screen = MMIO_BASE.checked_add(f.phys_base).and_then(|va| unsafe { fb::Screen::new(va as usize, f) });
    if uart.is_none() && screen.is_none() {
        return None;
    }
    let c = Console { uart, screen: screen.map(|s| SpinLock::new(255, Irql::High, s)) };
    // SAFETY: nothing reads CONSOLE before this single write (caller).
    unsafe { *(&raw mut CONSOLE) = Some(c) };
    console()
}

/// The console early started, for good: also the panic path's.
pub fn console() -> Option<&'static dyn EarlyConsole> {
    // SAFETY: CONSOLE is written once, by early, before any reader runs.
    unsafe { (*(&raw const CONSOLE)).as_ref().map(|c| c as &dyn EarlyConsole) }
}
