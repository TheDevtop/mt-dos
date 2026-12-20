// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! aarch64: a PL011 or Mini UART found through the DTB, 4 KiB-granule
//! descriptors, EL2 -> EL1h drop and MMU switch.

use core::arch::{asm, global_asm};

use base_bootabi::EarlyUartKind;
use base_rtl::elf64::EM_AARCH64;
use base_rtl::fdt::{self, Node};

use crate::Fail;
use crate::handoff::Attr;

pub const MACHINE: u16 = EM_AARCH64;
pub const R_RELATIVE: u32 = 1027;
pub const ARCH: base_bootabi::BootArch = base_bootabi::BootArch::Aarch64;

/// The firmware's console UART at its physical address (identity-mapped
/// by the firmware), as the firmware set it up.
pub struct Serial {
    kind: EarlyUartKind,
    base: u64,
}

fn uart_kind(n: &Node) -> Option<EarlyUartKind> {
    if n.is_compatible("arm,pl011") {
        return Some(EarlyUartKind::Pl011);
    }
    if n.is_compatible("brcm,bcm2835-aux-uart") {
        return Some(EarlyUartKind::MiniUart);
    }
    None
}

impl Serial {
    /// /chosen stdout-path if it names a UART we can drive, else the first
    /// PL011 or Mini UART; its address translated out of the buses above
    /// (the Pi's sit at bus address 0x7e..., seen at 0xfe...).
    pub fn init(dtb: Option<&[u8]>) -> Option<Serial> {
        let t = fdt::parse(dtb?).ok()?;
        let n = t
            .stdout()
            .filter(|n| uart_kind(n).is_some())
            .or_else(|| t.nodes().find(|n| uart_kind(n).is_some()))?;
        let base = t.translate(&n, n.reg().next()?.0)?;
        Some(Serial { kind: uart_kind(&n)?, base })
    }

    pub fn write_byte(&self, b: u8) {
        // PL011: FR.TXFF, DR. Mini UART: AUX_MU_LSR TX empty, AUX_MU_IO.
        let (status, busy, data) = match self.kind {
            EarlyUartKind::MiniUart => (self.base + 0x14, 0, self.base),
            _ => (self.base + 0x18, 1 << 5, self.base),
        };
        // SAFETY: base is the UART the firmware's DTB names, mapped as
        // device memory by the firmware and used only by the loader.
        unsafe {
            while (status as *const u32).read_volatile() & (1 << 5) == busy {
                core::hint::spin_loop();
            }
            (data as *mut u32).write_volatile(b as u32);
        }
    }

    pub fn uart(&self) -> (EarlyUartKind, u64) {
        (self.kind, self.base)
    }
}

/// What the hand-off needs of the CPU: 4 KiB granules, a PARange TCR can
/// take, and, if we run at EL2, no VHE (we drop to EL1 in place).
pub fn check() -> Result<(), Fail> {
    let (mmfr0, el): (u64, u64);
    // SAFETY: reading ID registers and CurrentEL has no side effects.
    unsafe { asm!("mrs {}, id_aa64mmfr0_el1", "mrs {}, CurrentEL", out(reg) mmfr0, out(reg) el, options(nomem, nostack, preserves_flags)) };
    if mmfr0 >> 28 & 0xF == 0xF {
        return Err(("no 4 KiB translation granule", mmfr0));
    }
    if mmfr0 & 0xF > 6 {
        return Err(("unknown PARange", mmfr0));
    }
    if el >> 2 & 3 == 2 {
        let hcr: u64;
        // SAFETY: at EL2, reading HCR_EL2 has no side effects.
        unsafe { asm!("mrs {}, hcr_el2", out(reg) hcr, options(nomem, nostack, preserves_flags)) };
        if hcr & 1 << 34 != 0 {
            return Err(("firmware runs EL2 with VHE (HCR_EL2.E2H)", hcr));
        }
    }
    Ok(())
}

const VALID: u64 = 1 << 0;
const TABLE: u64 = 1 << 1;
const AP_RO: u64 = 1 << 7;
const SH_INNER: u64 = 3 << 8;
const AF: u64 = 1 << 10;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;

// MAIR_EL1: index 0 Normal WB, 1 Device-nGnRnE, 2 Normal non-cacheable.
const MAIR: u64 = 0xFF | 0x00 << 8 | 0x44 << 16;
const ATTR_NORMAL: u64 = 0 << 2;
const ATTR_DEVICE: u64 = 1 << 2;
const ATTR_NC: u64 = 2 << 2;

// TCR_EL1: 48-bit halves, 4 KiB granules, inner-shareable WB walks. IPS is
// filled in from ID_AA64MMFR0_EL1.PARange at run time.
const TCR: u64 = 16 | 1 << 8 | 1 << 10 | 3 << 12 | 16 << 16 | 1 << 24 | 1 << 26 | 3 << 28 | 2 << 30;

pub fn table_entry(pa: u64) -> u64 {
    pa | VALID | TABLE
}

pub fn is_present(e: u64) -> bool {
    e & VALID != 0
}

/// A present entry at level l > 0 that maps memory instead of a table.
pub fn is_block(e: u64, l: u32) -> bool {
    l > 0 && e & TABLE == 0
}

pub fn entry_addr(e: u64) -> u64 {
    e & 0x0000_FFFF_FFFF_F000
}

/// A leaf at level 0 (4 KiB page) or 1 (2 MiB block).
pub fn leaf_entry(pa: u64, attr: Attr, level: u32) -> u64 {
    let mut e = pa | VALID | AF | UXN;
    if level == 0 {
        e |= TABLE;
    }
    match attr {
        Attr::Code => e |= ATTR_NORMAL | SH_INNER | AP_RO,
        Attr::RoData => e |= ATTR_NORMAL | SH_INNER | AP_RO | PXN,
        Attr::Data => e |= ATTR_NORMAL | SH_INNER | PXN,
        Attr::Framebuffer => e |= ATTR_NC | PXN,
        Attr::Device => e |= ATTR_DEVICE | PXN,
    }
    e
}

/// TTBR0 holds the identity trampoline, TTBR1 the kernel half.
pub fn split_roots() -> bool {
    true
}

// mtos_enter(ttbr0, ttbr1, stack_top, info, entry, mair, tcr). Page-aligned;
// the halt vectors share its page so the trampoline map covers both.
global_asm!(
    ".balign 4096",
    ".global mtos_enter",
    "mtos_enter:",
    "msr daifset, #0xf",
    "mrs x7, CurrentEL",
    "lsr x7, x7, #2",
    "cmp x7, #2",
    "b.ne 1f",
    // EL2 -> EL1h: AArch64 EL1, no VHE, timers and FP untrapped.
    "mov x7, #(1 << 31)",
    "msr hcr_el2, x7",
    "mov x7, #3",
    "msr cnthctl_el2, x7",
    "msr cntvoff_el2, xzr",
    "mrs x7, pmcr_el0",
    "ubfx x7, x7, #11, #5",
    "msr mdcr_el2, x7",
    "mov x7, #0x33ff",
    "msr cptr_el2, x7",
    "mov x7, #0x0800",
    "movk x7, #0x30d0, lsl #16",
    "msr sctlr_el1, x7",
    "adr x7, mtos_halt_vectors",
    "msr vbar_el1, x7",
    "mov x7, #0x3c5",
    "msr spsr_el2, x7",
    "adr x7, 1f",
    "msr elr_el2, x7",
    "isb",
    "eret",
    "1:",
    "msr mair_el1, x5",
    "mrs x7, id_aa64mmfr0_el1",
    "and x7, x7, #7",
    "orr x6, x6, x7, lsl #32",
    "msr tcr_el1, x6",
    "msr ttbr0_el1, x0",
    "msr ttbr1_el1, x1",
    "dsb ish",
    "tlbi vmalle1",
    "dsb ish",
    "isb",
    "mrs x7, sctlr_el1",
    "orr x7, x7, #1",
    "orr x7, x7, #(1 << 2)",
    "orr x7, x7, #(1 << 12)",
    "msr sctlr_el1, x7",
    "isb",
    "ic iallu",
    "dsb ish",
    "isb",
    "mov sp, x2",
    "mov x0, x3",
    "mov x29, xzr",
    "mov x30, xzr",
    "br x4",
    ".balign 2048",
    "mtos_halt_vectors:",
    ".rept 16",
    "wfe",
    "b .",
    ".balign 128",
    ".endr",
);

unsafe extern "C" {
    fn mtos_enter(ttbr0: u64, ttbr1: u64, stack_top: u64, info: u64, entry: u64, mair: u64, tcr: u64) -> !;
}

pub fn enter_page() -> u64 {
    mtos_enter as *const () as u64 & !0xFFF
}

/// # Safety
/// The roots must map the kernel, its stack, info and the trampoline page;
/// boot services must be gone; all of it must have been written back to the
/// point of coherency (clean_range) in case the MMU starts off.
pub unsafe fn enter(ttbr0: u64, ttbr1: u64, stack_top: u64, info: u64, entry: u64) -> ! {
    // SAFETY: forwarded from the caller.
    unsafe { mtos_enter(ttbr0, ttbr1, stack_top, info, entry, MAIR, TCR) }
}

/// Cleans [base, base+len) to the point of coherency.
pub fn clean_range(base: u64, len: u64) {
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no side effects.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    let line = 4u64 << (ctr >> 16 & 0xF);
    let mut a = base & !(line - 1);
    while a < base + len {
        // SAFETY: cleaning a cache line never changes memory contents.
        unsafe { asm!("dc cvac, {}", in(reg) a, options(nostack, preserves_flags)) };
        a += line;
    }
    // SAFETY: a barrier only orders the cleans above.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

pub fn halt() -> ! {
    loop {
        // SAFETY: parks the CPU.
        unsafe { asm!("msr daifset, #0xf", "wfe", options(nomem, nostack)) };
    }
}
