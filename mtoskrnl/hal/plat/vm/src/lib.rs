// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! QEMU platform: early UART consoles. Both are polled; an interrupt-fed
//! receive ring comes with the interrupt controller.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_bootabi::{BootInfo, EarlyUartKind, MMIO_BASE};
use mtoskrnl_hal_core::{EarlyConsole, HalCpuCore};

/// 16550 on x86 I/O ports (COM1 = 0x3F8).
pub struct Uart16550 {
    cpu: &'static dyn HalCpuCore,
    base: u16,
}

const THR: u16 = 0;
const IER: u16 = 1;
const FCR: u16 = 2;
const LCR: u16 = 3;
const MCR: u16 = 4;
const LSR: u16 = 5;
const LSR_DR: u8 = 1 << 0;
const LSR_THRE: u8 = 1 << 5;

impl Uart16550 {
    pub const fn new(cpu: &'static dyn HalCpuCore, base: u16) -> Uart16550 {
        Uart16550 { cpu, base }
    }

    fn rd(&self, reg: u16) -> u8 {
        // SAFETY: the UART's eight ports belong to this console alone.
        unsafe { self.cpu.port_read_u8(self.base + reg) }.unwrap_or(0)
    }

    fn wr(&self, reg: u16, v: u8) {
        // SAFETY: as rd.
        let _ = unsafe { self.cpu.port_write_u8(self.base + reg, v) };
    }

    /// 115200 8N1, FIFOs on, interrupts off.
    pub fn init(&self) {
        self.wr(IER, 0);
        self.wr(LCR, 0x80);
        self.wr(THR, 1);
        self.wr(IER, 0);
        self.wr(LCR, 0x03);
        self.wr(FCR, 0xC7);
        self.wr(MCR, 0x03);
    }
}

impl EarlyConsole for Uart16550 {
    fn write_byte(&self, b: u8) {
        while self.rd(LSR) & LSR_THRE == 0 {
            self.cpu.pause();
        }
        self.wr(THR, b);
    }

    fn try_read_byte(&self) -> Option<u8> {
        if self.rd(LSR) & LSR_DR == 0 {
            return None;
        }
        Some(self.rd(THR))
    }
}

/// ARM PL011, reached through the boot MMIO window.
pub struct Pl011 {
    base: usize,
}

const DR: usize = 0x00;
const FR: usize = 0x18;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;

impl Pl011 {
    /// # Safety
    /// base must be the virtual address of a mapped PL011 register block
    /// used by nothing else.
    pub const unsafe fn new(base: usize) -> Pl011 {
        Pl011 { base }
    }

    fn rd(&self, reg: usize) -> u32 {
        // SAFETY: base maps a PL011 (constructor contract).
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }

    fn wr(&self, reg: usize, v: u32) {
        // SAFETY: as rd.
        unsafe { ((self.base + reg) as *mut u32).write_volatile(v) }
    }
}

impl EarlyConsole for Pl011 {
    fn write_byte(&self, b: u8) {
        while self.rd(FR) & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        self.wr(DR, b as u32);
    }

    fn try_read_byte(&self) -> Option<u8> {
        if self.rd(FR) & FR_RXFE != 0 {
            return None;
        }
        Some(self.rd(DR) as u8)
    }
}

/// The console BootInfo describes, if this platform knows how to drive it.
pub enum Console {
    Uart16550(Uart16550),
    Pl011(Pl011),
}

impl Console {
    /// # Safety
    /// info must come from the bootloader, so an MMIO UART it names is mapped
    /// at MMIO_BASE + phys.
    pub unsafe fn from_boot(info: &BootInfo, cpu: &'static dyn HalCpuCore) -> Option<Console> {
        match info.early_uart_kind {
            k if k == EarlyUartKind::IoPort16550 as u32 => {
                let port = u16::try_from(info.early_uart_phys).ok()?;
                let u = Uart16550::new(cpu, port);
                u.init();
                Some(Console::Uart16550(u))
            }
            k if k == EarlyUartKind::Pl011 as u32 => {
                let va = usize::try_from(MMIO_BASE.checked_add(info.early_uart_phys)?).ok()?;
                // SAFETY: the bootloader mapped the UART there (caller contract).
                Some(Console::Pl011(unsafe { Pl011::new(va) }))
            }
            _ => None,
        }
    }

    pub fn get(&self) -> &dyn EarlyConsole {
        match self {
            Console::Uart16550(u) => u,
            Console::Pl011(u) => u,
        }
    }
}
