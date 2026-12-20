// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64: COM1, 4-level page-table entries, and the jump into the kernel.

use core::arch::{asm, global_asm};

use base_bootabi::EarlyUartKind;
use base_rtl::elf64::EM_X86_64;

use crate::handoff::Attr;

pub const MACHINE: u16 = EM_X86_64;
pub const R_RELATIVE: u32 = 8;
pub const ARCH: base_bootabi::BootArch = base_bootabi::BootArch::Amd64;

const COM1: u16 = 0x3F8;

pub struct Serial;

fn outb(port: u16, v: u8) {
    // SAFETY: the loader owns COM1; port I/O touches no memory.
    unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags)) };
}

fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: as outb.
    unsafe { asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

impl Serial {
    /// COM1 at 115200 8N1 with FIFOs; the kernel keeps using it for TX and RX.
    pub fn init(_dtb: Option<&[u8]>) -> Option<Serial> {
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 0x80);
        outb(COM1, 1);
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 0x03);
        outb(COM1 + 2, 0xC7);
        outb(COM1 + 4, 0x03);
        Some(Serial)
    }

    pub fn write_byte(&self, b: u8) {
        while inb(COM1 + 5) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        outb(COM1, b);
    }

    pub fn uart(&self) -> (EarlyUartKind, u64) {
        (EarlyUartKind::IoPort16550, COM1 as u64)
    }
}

const P: u64 = 1 << 0;
const W: u64 = 1 << 1;
const PWT: u64 = 1 << 3;
const PCD: u64 = 1 << 4;
const PS: u64 = 1 << 7;
const NX: u64 = 1 << 63;

/// Long mode and NX are all the hand-off needs, and UEFI gives both.
pub fn check() -> Result<(), crate::Fail> {
    Ok(())
}

pub fn table_entry(pa: u64) -> u64 {
    pa | P | W
}

pub fn is_present(e: u64) -> bool {
    e & P != 0
}

/// A present entry at level l > 0 that maps memory instead of a table.
pub fn is_block(e: u64, l: u32) -> bool {
    l > 0 && e & PS != 0
}

pub fn entry_addr(e: u64) -> u64 {
    e & 0x000F_FFFF_FFFF_F000
}

/// A leaf at level 0 (4 KiB) or 1 (2 MiB).
pub fn leaf_entry(pa: u64, attr: Attr, level: u32) -> u64 {
    let mut e = pa | P;
    if level == 1 {
        e |= PS;
    }
    match attr {
        Attr::Code => {}
        Attr::RoData => e |= NX,
        Attr::Data => e |= W | NX,
        // Uncached: no PAT programming yet, so no write-combining.
        Attr::Framebuffer | Attr::Device => e |= W | NX | PCD | PWT,
    }
    e
}

/// Both halves live in one PML4.
pub fn split_roots() -> bool {
    false
}

// mtos_enter(root, unused, stack_top, info, entry): switch to the kernel's
// tables and jump. Page-aligned so the identity map of one page covers it.
global_asm!(
    ".balign 4096",
    ".global mtos_enter",
    "mtos_enter:",
    "mov cr3, rdi",
    "mov rsp, rdx",
    "mov rdi, rcx",
    "xor ebp, ebp",
    "push 0",
    "jmp r8",
);

// The UEFI target's "C" ABI is Microsoft x64; the stub is written for SysV.
unsafe extern "sysv64" {
    fn mtos_enter(root: u64, _root1: u64, stack_top: u64, info: u64, entry: u64) -> !;
}

pub fn enter_page() -> u64 {
    mtos_enter as *const () as u64 & !0xFFF
}

/// # Safety
/// root must map the kernel, its stack, info and this code's page; boot
/// services must be gone.
pub unsafe fn enter(root: u64, _root1: u64, stack_top: u64, info: u64, entry: u64) -> ! {
    // SAFETY: interrupts off and DF clear for the kernel; NXE must be on
    // before tables with NX bits go live, WP so RO kernel pages stay RO.
    unsafe {
        asm!("cli", "cld", options(nomem, nostack));
        let (lo, hi): (u32, u32);
        asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") lo, out("edx") hi, options(nomem, nostack));
        asm!("wrmsr", in("ecx") 0xC000_0080u32, in("eax") lo | 1 << 11, in("edx") hi, options(nomem, nostack));
        asm!("mov {t}, cr0", "or {t}, {wp}", "mov cr0, {t}", t = out(reg) _, wp = const 1u64 << 16, options(nomem, nostack));
        mtos_enter(root, 0, stack_top, info, entry)
    }
}

pub fn halt() -> ! {
    loop {
        // SAFETY: parks the CPU.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}
