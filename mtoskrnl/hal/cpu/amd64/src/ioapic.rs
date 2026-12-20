// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The IOAPIC: routes global system interrupts to LAPIC vectors on the boot
//! CPU. One IOAPIC in M1.

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_UNSUPPORTED, MtStatus};
use mtoskrnl_hal_core::{Irql, SpinLock};

use crate::cpu::rdmsr;

const MSR_X2APIC_ID: u32 = 0x802;
const MASKED: u32 = 1 << 16;
const LEVEL: u32 = 1 << 15;
const ACTIVE_LOW: u32 = 1 << 13;

struct Io {
    // IOREGSEL at +0, IOWIN at +0x10.
    va: usize,
    gsi_base: u32,
    pins: u32,
}

// The select/window pair must not interleave (mtoskrnl-design.md §4.1).
static IO: SpinLock<Option<Io>> = SpinLock::new(82, Irql::Device, None);

impl Io {
    fn read(&self, reg: u32) -> u32 {
        // SAFETY: va maps the IOAPIC's registers (ioapic_init).
        unsafe {
            (self.va as *mut u32).write_volatile(reg);
            ((self.va + 0x10) as *const u32).read_volatile()
        }
    }

    fn write(&self, reg: u32, v: u32) {
        // SAFETY: as read.
        unsafe {
            (self.va as *mut u32).write_volatile(reg);
            ((self.va + 0x10) as *mut u32).write_volatile(v);
        }
    }

    fn pin(&self, gsi: u32) -> Result<u32, MtStatus> {
        gsi.checked_sub(self.gsi_base).filter(|&p| p < self.pins).ok_or(MTOS_ERR_INVALID_ARG)
    }
}

/// Takes the IOAPIC mapped at va, serving GSIs from gsi_base, and masks
/// every pin.
///
/// # Safety
/// va must map the IOAPIC's register page, uncached, for good.
pub unsafe fn ioapic_init(va: usize, gsi_base: u32) {
    let mut io = Io { va, gsi_base, pins: 0 };
    io.pins = (io.read(1) >> 16 & 0xFF) + 1;
    for p in 0..io.pins {
        io.write(0x10 + 2 * p, MASKED);
    }
    *IO.lock() = Some(io);
}

/// Delivers gsi as vector to this CPU.
pub fn ioapic_route(gsi: u32, vector: u8, active_low: bool, level: bool) -> Result<(), MtStatus> {
    let g = IO.lock();
    let io = g.as_ref().ok_or(MTOS_ERR_UNSUPPORTED)?;
    let p = io.pin(gsi)?;
    // SAFETY: the x2APIC ID MSR exists once x2APIC mode is on.
    let dest = unsafe { rdmsr(MSR_X2APIC_ID) } as u32;
    let mut lo = vector as u32;
    if active_low {
        lo |= ACTIVE_LOW;
    }
    if level {
        lo |= LEVEL;
    }
    io.write(0x10 + 2 * p, MASKED);
    io.write(0x11 + 2 * p, dest << 24);
    io.write(0x10 + 2 * p, lo);
    Ok(())
}

/// The version register, read through the mapping ioapic_init was given.
pub fn ioapic_version() -> Option<u32> {
    IO.lock().as_ref().map(|io| io.read(1))
}

pub fn ioapic_mask(gsi: u32) {
    let g = IO.lock();
    if let Some(io) = g.as_ref() {
        if let Ok(p) = io.pin(gsi) {
            io.write(0x10 + 2 * p, MASKED);
        }
    }
}
