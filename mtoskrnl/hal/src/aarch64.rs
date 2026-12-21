// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! aarch64 under a device tree: the GICv2 it names, PSCI, and the board:
//! a Raspberry Pi 4 / 400 (BCM2711) or else QEMU virt.

use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_bootabi::{BootInfo, EarlyUartKind, MMIO_BASE};
use mtoskrnl_hal_core::{DmaConstraints, DtDevice, EarlyConsole, HalPlatform, PhysAddr, VirtAddr, set_platform};
use mtoskrnl_hal_cpu_aarch64::{self as cpu, Psci, paging};
use mtoskrnl_hal_plat_rpi::{self as rpi, MiniUart, Rpi};
use mtoskrnl_hal_plat_vm::Console;

pub use cpu::{CPU, HZ, USER_UNDEF, user_test};

pub const ELF_MACHINE: u16 = base_rtl::elf64::EM_AARCH64;
/// R_AARCH64_RELATIVE.
pub const R_RELATIVE: u32 = 1027;

// The GIC distributor and CPU interface, from the device tree.
static GICD: AtomicU64 = AtomicU64::new(0);
static GICC: AtomicU64 = AtomicU64::new(0);
// The device tree: the bootloader's copy, which nothing frees.
static DTB: AtomicU64 = AtomicU64::new(0);
// The PSCI conduit: 0 none, 1 smc, 2 hvc.
static PSCI: AtomicU8 = AtomicU8::new(0);
// QEMU virt's ECAM PCI host, from the device tree: physical address (0:
// none), size and first bus.
static ECAM: AtomicU64 = AtomicU64::new(0);
static ECAM_LEN: AtomicU64 = AtomicU64::new(0);
static ECAM_BUS: AtomicU8 = AtomicU8::new(0);
// The buses of it mapped: 1 MiB of config space each, and QEMU puts its
// devices on bus 0.
const ECAM_BUSES: u64 = 16;
// Written once each, with interrupts off: by init, then init_platform.
static mut RPI_CFG: Option<rpi::Config> = None;
static mut RPI: Option<Rpi> = None;
static mut VIRT: Option<Virt> = None;
static mut PLATFORM: Option<&'static dyn HalPlatform> = None;

static mut UART: Option<Console> = None;
static mut MINI_UART: Option<MiniUart> = None;

/// The UART BootInfo names: a PL011, or a Pi's Mini UART.
///
/// # Safety
/// Once, from early; info must come from the bootloader, so the UART it
/// names is mapped at MMIO_BASE + phys.
pub(crate) unsafe fn uart(info: &BootInfo) -> Option<&'static dyn EarlyConsole> {
    if info.early_uart_kind == EarlyUartKind::MiniUart as u32 {
        let va = usize::try_from(MMIO_BASE.checked_add(info.early_uart_phys)?).ok()?;
        // SAFETY: the bootloader mapped it there, and this is the only
        // writer of MINI_UART, once, before anything reads it (caller).
        return unsafe { Some((*(&raw mut MINI_UART)).insert(MiniUart::new(va))) };
    }
    // SAFETY: the only writer of UART, once, before anything reads it
    // (caller).
    unsafe { Some((*(&raw mut UART)).insert(Console::from_boot(info, crate::CPU_REF)?).get()) }
}

fn psci() -> Option<Psci> {
    match PSCI.load(Ordering::Relaxed) {
        1 => Some(Psci::Smc),
        2 => Some(Psci::Hvc),
        _ => None,
    }
}

// QEMU virt: coherent DMA anywhere, and PCI through the ECAM host the
// firmware has already enumerated: buses from first on, mapped at ecam (0:
// no host).
struct Virt {
    ecam: usize,
    first: u8,
    buses: usize,
}

impl Virt {
    // The config register for bus:dev.func at offset; None for a bus not
    // mapped, where no function answers.
    fn cfg_reg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<Option<usize>, MtStatus> {
        if self.ecam == 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        if dev >= 32 || func >= 8 || !matches!(width, 1 | 2 | 4) || offset % width != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let Some(b) = bus.checked_sub(self.first).map(|b| b as usize).filter(|b| *b < self.buses) else {
            return Ok(None);
        };
        Ok(Some(self.ecam + (b << 20 | (dev as usize) << 15 | (func as usize) << 12 | offset as usize)))
    }
}

impl HalPlatform for Virt {
    fn dma_constraints(&self) -> DmaConstraints {
        DmaConstraints { max_phys: u64::MAX, coherent: true }
    }

    fn pci_read_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u32, MtStatus> {
        let Some(r) = self.cfg_reg(bus, dev, func, offset, width)? else {
            return Ok(u32::MAX >> (32 - 8 * width as u32));
        };
        // SAFETY: r is a config register in the mapped ECAM window, aligned
        // to width.
        Ok(unsafe {
            match width {
                1 => (r as *const u8).read_volatile() as u32,
                2 => (r as *const u16).read_volatile() as u32,
                _ => (r as *const u32).read_volatile(),
            }
        })
    }

    unsafe fn pci_write_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8, val: u32) -> Result<(), MtStatus> {
        let Some(r) = self.cfg_reg(bus, dev, func, offset, width)? else {
            return Ok(());
        };
        // SAFETY: as pci_read_cfg; the caller is entitled to the function.
        unsafe {
            match width {
                1 => (r as *mut u8).write_volatile(val as u8),
                2 => (r as *mut u16).write_volatile(val as u16),
                _ => (r as *mut u32).write_volatile(val),
            }
        }
        Ok(())
    }

    // virt's ranges put PCI memory at the same CPU addresses.
    fn pci_mem_phys(&self, a: u64) -> Option<u64> {
        Some(a)
    }

    fn power_off(&self) -> ! {
        if let Some(p) = psci() {
            p.system_off();
        }
        halt()
    }

    fn reboot(&self) -> ! {
        if let Some(p) = psci() {
            p.system_reset();
        }
        halt()
    }
}

fn halt() -> ! {
    loop {
        mtoskrnl_hal_core::cpu().halt();
    }
}

/// Installs the vectors and reads the device tree.
///
/// # Safety
/// Once, first thing on the boot CPU after early, interrupts masked, boot
/// stack live; info must come from the bootloader.
pub unsafe fn init(info: &BootInfo, o: &mut dyn Write) -> Result<(), MtStatus> {
    // SAFETY: forwarded from the caller.
    unsafe { cpu::init() };
    let _ = writeln!(o, "hal: vectors ok");
    // SAFETY: the DTB is the bootloader's copy, firmware data mapped in the
    // HHDM that nothing frees or writes.
    let t = unsafe { mtoskrnl_hal_fw_dt::from_hhdm(info.dtb_phys, info.hhdm_offset) }?;
    DTB.store(info.dtb_phys, Ordering::Relaxed);
    let (d, c) = mtoskrnl_hal_fw_dt::gic(&t).ok_or(MTOS_ERR_NOT_FOUND)?;
    GICD.store(d, Ordering::Relaxed);
    GICC.store(c, Ordering::Relaxed);
    let conduit = match mtoskrnl_hal_fw_dt::psci(&t) {
        Some("smc") => 1,
        Some(_) => 2,
        None => 0,
    };
    PSCI.store(conduit, Ordering::Relaxed);
    if let Some((pa, len, first)) = mtoskrnl_hal_fw_dt::ecam(&t) {
        ECAM.store(pa, Ordering::Relaxed);
        ECAM_LEN.store(len, Ordering::Relaxed);
        ECAM_BUS.store(first, Ordering::Relaxed);
    }
    // SAFETY: once, before anything reads RPI_CFG (caller).
    unsafe { *(&raw mut RPI_CFG) = rpi::probe(&t) };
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

/// Brings up the board init found and registers it as the platform: on a
/// Raspberry Pi, maps its mailbox and PCIe registers through map, takes the
/// mailbox buffer from dma(len, max_phys) and has the firmware reload the
/// VL805 USB controller; on QEMU virt, maps the ECAM PCI host's first buses.
///
/// # Safety
/// Once, after init_timer; map must map device memory, and dma return DMA
/// memory, for good.
pub unsafe fn init_platform(
    map: &mut dyn FnMut(PhysAddr, usize) -> Result<VirtAddr, MtStatus>,
    dma: &mut dyn FnMut(usize, u64) -> Result<(PhysAddr, VirtAddr), MtStatus>,
    o: &mut dyn Write,
) -> Result<(), MtStatus> {
    // SAFETY: init wrote RPI_CFG before; this is the only writer of RPI
    // and PLATFORM, once, before anything reads them.
    unsafe {
        let p: &'static dyn HalPlatform = match *(&raw const RPI_CFG) {
            Some(cfg) => {
                let r = Rpi::new(&cfg, map, dma, psci())?;
                let up = r.link_up();
                let vl805 = if up { r.notify_vl805() } else { Ok(false) };
                let _ = writeln!(o, "rpi: pcie link {}, vl805 {vl805:?}", if up { "up" } else { "down" });
                if up {
                    let _ = writeln!(o, "rpi: pcie bar0 {:x?}", r.assign_bar0());
                }
                (*(&raw mut RPI)).insert(r)
            }
            None => {
                let (pa, first) = (ECAM.load(Ordering::Relaxed), ECAM_BUS.load(Ordering::Relaxed));
                let buses = (ECAM_LEN.load(Ordering::Relaxed) >> 20).min(ECAM_BUSES) as usize;
                let ecam = if pa != 0 && buses > 0 { map(PhysAddr(pa), buses << 20)?.0 } else { 0 };
                if ecam != 0 {
                    let _ = writeln!(o, "virt: pci ecam {pa:#x}, {buses} buses");
                }
                (*(&raw mut VIRT)).insert(Virt { ecam, first, buses })
            }
        };
        set_platform((*(&raw mut PLATFORM)).insert(p));
    }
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

/// The device tree's enabled devices; empty before init. Uses the heap.
pub fn dt_devices() -> Vec<DtDevice> {
    let phys = DTB.load(Ordering::Relaxed);
    if phys == 0 {
        return Vec::new();
    }
    // SAFETY: init parsed the DTB there; the bootloader's copy is firmware
    // data in the HHDM, never freed or written.
    match unsafe { mtoskrnl_hal_fw_dt::from_hhdm(phys, base_bootabi::HHDM_BASE) } {
        Ok(t) => mtoskrnl_hal_fw_dt::devices(&t),
        Err(_) => Vec::new(),
    }
}
