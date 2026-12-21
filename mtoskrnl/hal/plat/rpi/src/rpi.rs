// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use base_abi::{
    MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED,
    MtStatus,
};
use mtoskrnl_hal_core::{DmaConstraints, EarlyConsole, HalPlatform, Irql, PhysAddr, SpinLock, VirtAddr, cpu};
use mtoskrnl_hal_cpu_aarch64::Psci;

use crate::Config;

// The ARM side of the VideoCore mailboxes: we read mailbox 0 and write
// mailbox 1.
const MBOX_READ: usize = 0x00;
const MBOX_STATUS0: usize = 0x18;
const MBOX_WRITE: usize = 0x20;
const MBOX_STATUS1: usize = 0x38;
const MBOX_FULL: u32 = 1 << 31;
const MBOX_EMPTY: u32 = 1 << 30;
const CHAN_PROPERTY: u32 = 8;
const BUF_LEN: usize = 4096;
const REPLY_OK: u32 = 0x8000_0000;
const MBOX_TIMEOUT_NS: u64 = 1_000_000_000;

const TAG_NOTIFY_XHCI_RESET: u32 = 0x0003_0058;
const VL805: u32 = 0x3483_1106;

// brcmstb registers. Bus 0 is the root port, whose config space is the
// register block's start; a function below it is selected through
// EXT_CFG_INDEX and shows at EXT_CFG_DATA.
const EXT_CFG_DATA: usize = 0x8000;
const EXT_CFG_INDEX: usize = 0x9000;
const MISC_PCIE_STATUS: usize = 0x4068;
const PHYLINKUP: u32 = 1 << 4;
const DL_ACTIVE: u32 = 1 << 5;
const SECONDARY_BUS: u8 = 0x19;
// Outbound window 0: CPU addresses from base to limit, in MiB, reach PCI
// memory from WIN0_LO/HI on.
const WIN0_LO: usize = 0x400C;
const WIN0_HI: usize = 0x4010;
const WIN0_BASE_LIMIT: usize = 0x4070;
const WIN0_BASE_HI: usize = 0x4080;
const WIN0_LIMIT_HI: usize = 0x4084;
// Config space: the command register, the root port's memory window and
// a device's first BAR.
const COMMAND: u8 = 0x04;
const MEM_SPACE: u32 = 1 << 1;
const BUS_MASTER: u32 = 1 << 2;
const MEM_WINDOW: u8 = 0x20;
const BAR0: u8 = 0x10;

// The index/data pair must not interleave (mtoskrnl-design.md §4.1).
static PCI: SpinLock<()> = SpinLock::new(85, Irql::Device, ());

pub struct Rpi {
    mbox: usize,
    pcie: usize,
    // The property buffer: HHDM address and what the VideoCore calls it.
    buf: usize,
    buf_bus: u32,
    mem_bus: u64,
    mem_phys: u64,
    mem_size: u64,
    dma_end: u64,
    psci: Option<Psci>,
}

fn rd(base: usize, reg: usize) -> u32 {
    // SAFETY: base maps a register block of this platform (Rpi::new) and
    // reg lies within it.
    unsafe { ((base + reg) as *const u32).read_volatile() }
}

fn wr(base: usize, reg: usize, v: u32) {
    // SAFETY: as rd.
    unsafe { ((base + reg) as *mut u32).write_volatile(v) }
}

impl Rpi {
    /// Maps the mailbox and the PCIe registers through map and takes a
    /// property buffer the VideoCore can reach from dma(len, max_phys).
    ///
    /// # Safety
    /// cfg must come from probe on this machine's device tree; map must map
    /// device memory, and dma return DMA memory, for good.
    pub unsafe fn new(
        cfg: &Config,
        map: &mut dyn FnMut(PhysAddr, usize) -> Result<VirtAddr, MtStatus>,
        dma: &mut dyn FnMut(usize, u64) -> Result<(PhysAddr, VirtAddr), MtStatus>,
        psci: Option<Psci>,
    ) -> Result<Rpi, MtStatus> {
        let mbox = map(PhysAddr(cfg.mbox), 0x40)?.0;
        let pcie = map(PhysAddr(cfg.pcie), cfg.pcie_size as usize)?.0;
        let (pa, va) = dma(BUF_LEN, cfg.vc_phys + cfg.vc_size)?;
        let bus = pa.0.checked_sub(cfg.vc_phys).map(|o| o + cfg.vc_bus).ok_or(MTOS_ERR_NO_MEM)?;
        let buf_bus = u32::try_from(bus).map_err(|_| MTOS_ERR_NO_MEM)?;
        Ok(Rpi {
            mbox,
            pcie,
            buf: va.0,
            buf_bus,
            mem_bus: cfg.mem_bus,
            mem_phys: cfg.mem_phys,
            mem_size: cfg.mem_size,
            dma_end: cfg.dma_end,
            psci,
        })
    }

    pub fn link_up(&self) -> bool {
        rd(self.pcie, MISC_PCIE_STATUS) & (PHYLINKUP | DL_ACTIVE) == PHYLINKUP | DL_ACTIVE
    }

    /// Tells the firmware the VL805 USB controller below the root port
    /// was (re)set, so it loads the controller's firmware again, as Linux
    /// does after link-up. Ok(false) if there is no VL805.
    pub fn notify_vl805(&self) -> Result<bool, MtStatus> {
        let bus = self.pci_read_cfg(0, 0, 0, SECONDARY_BUS, 1)? as u8;
        if bus == 0 || self.pci_read_cfg(bus, 0, 0, 0, 4)? != VL805 {
            return Ok(false);
        }
        let mut v = [(bus as u32) << 20];
        self.property(TAG_NOTIFY_XHCI_RESET, &mut v)?;
        Ok(true)
    }

    /// Puts BAR0 of the device below the root port at the start of the
    /// device tree's outbound window, programming that window and the
    /// root port's to match: the UEFI firmware assigns its own, which the
    /// tree does not describe. Returns BAR0's PCI address. The device's
    /// memory space is left as it was; its driver turns it on.
    pub fn assign_bar0(&self) -> Result<u64, MtStatus> {
        let bus = self.pci_read_cfg(0, 0, 0, SECONDARY_BUS, 1)? as u8;
        if bus == 0 {
            return Err(MTOS_ERR_NOT_FOUND);
        }
        let end = self.mem_bus + self.mem_size;
        // The root port forwards only 32-bit memory, in 1 MiB steps.
        if self.mem_size == 0 || end > 1 << 32 || self.mem_bus % (1 << 20) != 0 || self.mem_size % (1 << 20) != 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let (base, limit) = (self.mem_phys >> 20, (self.mem_phys + self.mem_size - 1) >> 20);
        wr(self.pcie, WIN0_LO, self.mem_bus as u32);
        wr(self.pcie, WIN0_HI, (self.mem_bus >> 32) as u32);
        wr(self.pcie, WIN0_BASE_LIMIT, (limit as u32 & 0xFFF) << 20 | (base as u32 & 0xFFF) << 4);
        wr(self.pcie, WIN0_BASE_HI, (base >> 12) as u32 & 0xFF);
        wr(self.pcie, WIN0_LIMIT_HI, (limit >> 12) as u32 & 0xFF);

        let get = |b, off, w| self.pci_read_cfg(b, 0, 0, off, w);
        // SAFETY: the platform owns the root port, and the device below it
        // until its driver loads, which is after boot.
        let set = |b, off, w, v| unsafe { self.pci_write_cfg(b, 0, 0, off, w, v) };
        set(0, MEM_WINDOW, 4, (end - 1) as u32 & 0xFFF0_0000 | (self.mem_bus >> 16) as u32 & 0xFFF0)?;
        set(0, COMMAND, 2, get(0, COMMAND, 2)? | MEM_SPACE | BUS_MASTER)?;

        // The BAR is sized with decoding off, so the all-ones probe claims
        // nothing.
        let cmd = get(bus, COMMAND, 2)?;
        set(bus, COMMAND, 2, cmd & !MEM_SPACE)?;
        let lo = get(bus, BAR0, 4)?;
        if lo & 1 != 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let wide = (lo >> 1) & 3 == 2;
        set(bus, BAR0, 4, u32::MAX)?;
        let mut mask = (get(bus, BAR0, 4)? & !0xF) as u64 | 0xFFFF_FFFF << 32;
        if wide {
            set(bus, BAR0 + 4, 4, u32::MAX)?;
            mask = mask & 0xFFFF_FFFF | (get(bus, BAR0 + 4, 4)? as u64) << 32;
        }
        let size = (!mask).wrapping_add(1);
        if size == 0 || size > self.mem_size || self.mem_bus % size != 0 {
            return Err(MTOS_ERR_NO_MEM);
        }
        set(bus, BAR0, 4, self.mem_bus as u32 | lo & 0xF)?;
        if wide {
            set(bus, BAR0 + 4, 4, (self.mem_bus >> 32) as u32)?;
        }
        set(bus, COMMAND, 2, cmd)?;
        Ok(self.mem_bus)
    }

    /// One property-channel request: tag with val as its value buffer,
    /// replaced by the reply. Only during boot, one call at a time.
    fn property(&self, tag: u32, val: &mut [u32]) -> Result<(), MtStatus> {
        let words = 6 + val.len();
        if words * 4 > BUF_LEN {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        // SAFETY: buf is this platform's own DMA page, used one call at a
        // time.
        let b = unsafe { core::slice::from_raw_parts_mut(self.buf as *mut u32, words) };
        b[..5].copy_from_slice(&[words as u32 * 4, 0, tag, val.len() as u32 * 4, 0]);
        b[5..5 + val.len()].copy_from_slice(val);
        b[words - 1] = 0;
        let c = cpu();
        c.clean_dcache_range(VirtAddr(self.buf), words * 4);
        let deadline = c.monotonic_ns() + MBOX_TIMEOUT_NS;
        let wait = |reg, bit| {
            while rd(self.mbox, reg) & bit != 0 {
                if c.monotonic_ns() > deadline {
                    return Err(MTOS_ERR_TIMEOUT);
                }
                c.pause();
            }
            Ok(())
        };
        wait(MBOX_STATUS1, MBOX_FULL)?;
        wr(self.mbox, MBOX_WRITE, self.buf_bus | CHAN_PROPERTY);
        loop {
            wait(MBOX_STATUS0, MBOX_EMPTY)?;
            if rd(self.mbox, MBOX_READ) & 0xF == CHAN_PROPERTY {
                break;
            }
        }
        c.inv_dcache_range(VirtAddr(self.buf), words * 4);
        // SAFETY: as above; the VideoCore is done with it.
        let b = unsafe { core::slice::from_raw_parts(self.buf as *const u32, words) };
        if b[1] != REPLY_OK || b[4] & REPLY_OK == 0 {
            return Err(MTOS_ERR_IO);
        }
        val.copy_from_slice(&b[5..5 + val.len()]);
        Ok(())
    }

    // The config register for bus:dev.func at offset, under the PCI lock.
    // None where no function can answer: past the root port's function 0,
    // past the single device below it, or with the link down.
    fn cfg_reg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<Option<usize>, MtStatus> {
        if dev >= 32 || func >= 8 || !matches!(width, 1 | 2 | 4) || offset % width != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if bus == 0 {
            return Ok((dev == 0 && func == 0).then(|| self.pcie + offset as usize));
        }
        // SAFETY: the root port's secondary bus number register.
        let secondary = unsafe { ((self.pcie + SECONDARY_BUS as usize) as *const u8).read_volatile() };
        if bus != secondary || dev != 0 || !self.link_up() {
            return Ok(None);
        }
        wr(self.pcie, EXT_CFG_INDEX, (bus as u32) << 20 | (func as u32) << 12);
        Ok(Some(self.pcie + EXT_CFG_DATA + offset as usize))
    }
}

impl HalPlatform for Rpi {
    fn dma_constraints(&self) -> DmaConstraints {
        DmaConstraints { max_phys: self.dma_end, coherent: false }
    }

    fn pci_read_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u32, MtStatus> {
        let _g = PCI.lock();
        let Some(r) = self.cfg_reg(bus, dev, func, offset, width)? else {
            return Ok(u32::MAX >> (32 - 8 * width as u32));
        };
        // SAFETY: r is a config register in the mapped PCIe block, aligned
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
        let _g = PCI.lock();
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

    fn pci_mem_phys(&self, a: u64) -> Option<u64> {
        a.checked_sub(self.mem_bus).filter(|&o| o < self.mem_size).map(|o| self.mem_phys + o)
    }

    fn power_off(&self) -> ! {
        if let Some(p) = self.psci {
            p.system_off();
        }
        loop {
            cpu().halt();
        }
    }

    fn reboot(&self) -> ! {
        if let Some(p) = self.psci {
            p.system_reset();
        }
        loop {
            cpu().halt();
        }
    }
}

/// The auxiliary Mini UART, as the firmware left it: its baud rate follows
/// the VideoCore's clock, so it is never reprogrammed.
pub struct MiniUart {
    base: usize,
}

// From the register block's start, AUX_MU_IO_REG.
const MU_IO: usize = 0x00;
const MU_LSR: usize = 0x14;
const LSR_DATA_READY: u32 = 1 << 0;
const LSR_TX_EMPTY: u32 = 1 << 5;

impl MiniUart {
    /// # Safety
    /// base must be the virtual address of a mapped Mini UART register
    /// block (AUX_MU_IO_REG first) used by nothing else.
    pub const unsafe fn new(base: usize) -> MiniUart {
        MiniUart { base }
    }

    fn rd(&self, reg: usize) -> u32 {
        // SAFETY: base maps a Mini UART (constructor contract).
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }

    fn wr(&self, reg: usize, v: u32) {
        // SAFETY: as rd.
        unsafe { ((self.base + reg) as *mut u32).write_volatile(v) }
    }
}

impl EarlyConsole for MiniUart {
    fn write_byte(&self, b: u8) {
        while self.rd(MU_LSR) & LSR_TX_EMPTY == 0 {
            core::hint::spin_loop();
        }
        self.wr(MU_IO, b as u32);
    }

    fn try_read_byte(&self) -> Option<u8> {
        if self.rd(MU_LSR) & LSR_DATA_READY == 0 {
            return None;
        }
        Some(self.rd(MU_IO) as u8)
    }
}
