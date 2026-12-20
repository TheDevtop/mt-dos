// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! aarch64 under a device tree: the GICv2 it names.

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::{MTOS_ERR_NOT_FOUND, MtStatus};
use base_bootabi::BootInfo;
use mtoskrnl_hal_core::{PhysAddr, VirtAddr};
use mtoskrnl_hal_cpu_aarch64::{self as cpu, paging};

pub use cpu::{CPU, HZ, USER_UNDEF, user_test};

pub const ELF_MACHINE: u16 = base_rtl::elf64::EM_AARCH64;
/// R_AARCH64_RELATIVE.
pub const R_RELATIVE: u32 = 1027;

// The GIC distributor and CPU interface, from the device tree.
static GICD: AtomicU64 = AtomicU64::new(0);
static GICC: AtomicU64 = AtomicU64::new(0);

/// Installs the vectors and reads the device tree.
///
/// # Safety
/// Once, first thing on the boot CPU after early, interrupts masked, boot
/// stack live; info must come from the bootloader.
pub unsafe fn init(info: &BootInfo, o: &mut dyn Write) -> Result<(), MtStatus> {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::init() };
    let _ = writeln!(o, "hal: vectors ok");
    // SAFETY: the DTB is firmware RAM, which the bootloader maps in the
    // HHDM, and nothing reclaims it before vm::init, after this.
    let t = unsafe { mtoskrnl_hal_fw_dt::from_hhdm(info.dtb_phys, info.hhdm_offset) }?;
    let (d, c) = mtoskrnl_hal_fw_dt::gic(&t).ok_or(MTOS_ERR_NOT_FOUND)?;
    GICD.store(d, Ordering::Relaxed);
    GICC.store(c, Ordering::Relaxed);
    let _ = writeln!(o, "dt: gic {d:#x} {c:#x}");
    Ok(())
}

/// The kernel-half root the bootloader left in TTBR1.
pub fn boot_root() -> PhysAddr {
    PhysAddr(cpu::read_ttbr1() & paging::PTE_ADDR)
}

/// Maps the GIC through map and starts it.
///
/// # Safety
/// Once, after init, interrupts masked; map must map device memory for
/// good.
pub unsafe fn init_interrupts(map: &mut dyn FnMut(PhysAddr, usize) -> Result<VirtAddr, MtStatus>) -> Result<(), MtStatus> {
    let d = map(PhysAddr(GICD.load(Ordering::Relaxed)), 0x1000)?;
    let c = map(PhysAddr(GICC.load(Ordering::Relaxed)), 0x2000)?;
    // SAFETY: the device tree puts the GIC there and both map it for good.
    unsafe { cpu::gic_init(d.0, c.0) };
    Ok(())
}

/// Starts the virtual timer at HZ; returns the counter's frequency in Hz.
///
/// # Safety
/// Once, after init_interrupts, interrupts masked.
pub unsafe fn init_timer() -> Result<u64, MtStatus> {
    // SAFETY: forwarded from the caller.
    Ok(unsafe { cpu::init_timer() })
}

/// # Safety
/// The vectors, the GIC and the scheduler must be ready.
pub unsafe fn enable_interrupts() {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::enable_interrupts() }
}

/// The interrupt controller's version register, read through its mapping.
pub fn intc_version() -> Option<u32> {
    cpu::gic_version()
}

/// Delivers driver IRQ irq (a GIC SPI's INTID, level-triggered) to device
/// slot slot.
pub fn route_irq(irq: u32, slot: usize) -> Result<(), MtStatus> {
    cpu::gic_route(irq, slot, true)
}

pub fn unroute_irq(irq: u32) {
    cpu::gic_mask(irq);
}
