// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64 under ACPI: the IOAPIC from the MADT, ISA IRQs through its
//! interrupt source overrides.

use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_bootabi::BootInfo;
use mtoskrnl_hal_core::{DmaConstraints, DtDevice, EarlyConsole, HalPlatform, PhysAddr, VirtAddr, set_platform};
use mtoskrnl_hal_cpu_amd64 as cpu;
use mtoskrnl_hal_plat_vm::Console;

pub use cpu::{CPU, HZ, USER_UNDEF, user_test};

pub const ELF_MACHINE: u16 = base_rtl::elf64::EM_X86_64;
/// R_X86_64_RELATIVE.
pub const R_RELATIVE: u32 = 8;

// Where each ISA IRQ arrives, from the MADT: gsi, then bit 32 active low,
// bit 33 level, bit 34 known.
static ISA: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
// The first IOAPIC: address, then its GSI base from bit 32; 0 if none.
static IOAPIC: AtomicU64 = AtomicU64::new(0);

static mut UART: Option<Console> = None;

/// The UART BootInfo names: COM1.
///
/// # Safety
/// Once, from early; info must come from the bootloader.
pub(crate) unsafe fn uart(info: &BootInfo) -> Option<&'static dyn EarlyConsole> {
    // SAFETY: the only writer of UART, once, before anything reads it
    // (caller).
    unsafe { Some((*(&raw mut UART)).insert(Console::from_boot(info, crate::CPU_REF)?).get()) }
}

// A PC: coherent DMA anywhere, PCI through ports 0xCF8/0xCFC.
struct Pc;

impl HalPlatform for Pc {
    fn dma_constraints(&self) -> DmaConstraints {
        DmaConstraints { max_phys: u64::MAX, coherent: true }
    }

    fn pci_read_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u32, MtStatus> {
        cpu::pci_read_cfg(bus, dev, func, offset, width)
    }

    unsafe fn pci_write_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8, val: u32) -> Result<(), MtStatus> {
        // SAFETY: forwarded from the caller.
        unsafe { cpu::pci_write_cfg(bus, dev, func, offset, width, val) }
    }

    fn pci_mem_phys(&self, a: u64) -> Option<u64> {
        Some(a)
    }

    // Powering off takes ACPI's \_S5 from AML, which nothing here reads.
    fn power_off(&self) -> ! {
        halt()
    }

    fn reboot(&self) -> ! {
        // SAFETY: 0xCF9 is the chipset's reset control register; 6 asks
        // for a hard reset.
        unsafe { cpu::outb(0xCF9, 0x06) };
        halt()
    }
}

static PC: &dyn HalPlatform = &Pc;

fn halt() -> ! {
    loop {
        mtoskrnl_hal_core::cpu().halt();
    }
}

/// Loads the descriptor tables and reads the MADT.
///
/// # Safety
/// Once, first thing on the boot CPU after early, interrupts off, boot
/// stack live; info must come from the bootloader.
pub unsafe fn init(info: &BootInfo, o: &mut dyn Write) -> Result<(), MtStatus> {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::init() };
    let _ = writeln!(o, "hal: gdt idt ok");
    // SAFETY: the bootloader maps all firmware RAM, which holds the ACPI
    // tables, in the HHDM.
    let m = match unsafe { mtoskrnl_hal_fw_acpi::find_madt_hhdm(info.acpi_rsdp_phys, info.hhdm_offset) } {
        Ok(m) => m,
        Err(e) => {
            let _ = writeln!(o, "acpi: error {e}");
            return Ok(());
        }
    };
    for (i, a) in ISA.iter().enumerate() {
        if let Some(r) = m.isa_irq_route(i as u8) {
            a.store(r.gsi as u64 | (r.active_low as u64) << 32 | (r.level as u64) << 33 | 1 << 34, Ordering::Relaxed);
        }
    }
    if m.nioapic > 0 {
        let io = m.ioapics[0];
        IOAPIC.store(io.addr as u64 | (io.gsi_base as u64) << 32, Ordering::Relaxed);
    }
    let r = m.isa_irq_route(1).unwrap();
    let _ = writeln!(o, "acpi: {} ioapic, isa irq1 -> gsi {}", m.nioapic, r.gsi);
    Ok(())
}

/// The root the bootloader left running.
pub fn boot_root() -> PhysAddr {
    PhysAddr(cpu::read_cr3() & !0xFFF)
}

/// Maps the IOAPIC through map and masks its pins.
///
/// # Safety
/// Once, after init, interrupts off; map must map device memory for good.
pub unsafe fn init_interrupts(map: &mut dyn FnMut(PhysAddr, usize) -> Result<VirtAddr, MtStatus>) -> Result<(), MtStatus> {
    let io = IOAPIC.load(Ordering::Relaxed);
    if io == 0 {
        return Ok(());
    }
    let va = map(PhysAddr(io & 0xFFFF_FFFF), 0x20)?;
    // SAFETY: the MADT puts an IOAPIC there and va maps it for good.
    unsafe { cpu::ioapic_init(va.0, (io >> 32) as u32) };
    Ok(())
}

/// Registers the PC as the platform; nothing to bring up.
///
/// # Safety
/// Once, after init_timer.
pub unsafe fn init_platform(
    _map: &mut dyn FnMut(PhysAddr, usize) -> Result<VirtAddr, MtStatus>,
    _dma: &mut dyn FnMut(usize, u64) -> Result<(PhysAddr, VirtAddr), MtStatus>,
    _o: &mut dyn Write,
) -> Result<(), MtStatus> {
    set_platform(&PC);
    Ok(())
}

/// Starts the LAPIC timer at HZ; returns the clock's frequency in Hz.
///
/// # Safety
/// Once, after init_interrupts, interrupts off.
pub unsafe fn init_timer() -> Result<u64, MtStatus> {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::init_timer() }
}

/// # Safety
/// The trap handlers, interrupt controller and scheduler must be ready.
pub unsafe fn enable_interrupts() {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::enable_interrupts() }
}

/// The interrupt controller's version register, read through its mapping.
pub fn intc_version() -> Option<u32> {
    cpu::ioapic_version()
}

/// Delivers driver IRQ irq (an ISA IRQ) to device slot slot.
pub fn route_irq(irq: u32, slot: usize) -> Result<(), MtStatus> {
    let r = ISA.get(irq as usize).map_or(0, |a| a.load(Ordering::Relaxed));
    if r & 1 << 34 == 0 {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    if slot >= cpu::DEVICE_SLOTS as usize {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    cpu::ioapic_route(r as u32, cpu::VEC_DEVICE + slot as u8, r & 1 << 32 != 0, r & 1 << 33 != 0)
}

pub fn unroute_irq(irq: u32) {
    if let Some(a) = ISA.get(irq as usize) {
        cpu::ioapic_mask(a.load(Ordering::Relaxed) as u32);
    }
}

/// A PC has no device tree.
pub fn dt_devices() -> Vec<DtDevice> {
    Vec::new()
}
