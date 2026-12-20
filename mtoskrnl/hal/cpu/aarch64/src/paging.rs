// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 4-level, 4 KiB-granule translation tables, reached through the HHDM.
//! TTBR1 holds the kernel half for good; TTBR0 the running user space.

use core::arch::asm;

use base_abi::{MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MtStatus};
use mtoskrnl_hal_core::{PhysAddr, Prot, VirtAddr};

pub const PTE_VALID: u64 = 1 << 0;
/// A table at levels 3-1, a page at level 0; clear above level 0, a block.
pub const PTE_TABLE: u64 = 1 << 1;
// MAIR_EL1 as the bootloader set it: 0 Normal WB, 1 Device-nGnRnE.
pub const PTE_NORMAL: u64 = 0 << 2;
pub const PTE_DEVICE: u64 = 1 << 2;
pub const PTE_USER: u64 = 1 << 6;
pub const PTE_RO: u64 = 1 << 7;
pub const PTE_SH_INNER: u64 = 3 << 8;
pub const PTE_AF: u64 = 1 << 10;
pub const PTE_NG: u64 = 1 << 11;
pub const PTE_PXN: u64 = 1 << 53;
pub const PTE_UXN: u64 = 1 << 54;
pub const PTE_ADDR: u64 = 0x0000_FFFF_FFFF_F000;

// TCR_EL1.T0SZ for a 47-bit TTBR0: user space ends at USER_VA_END.
const T0SZ: u64 = 17;

fn index(va: usize, level: u32) -> usize {
    va >> (12 + 9 * level) & 0x1FF
}

/// # Safety
/// hhdm + table must be a mapped page-table page.
unsafe fn entry(hhdm: u64, table: u64, i: usize) -> *mut u64 {
    (hhdm + table + 8 * i as u64) as *mut u64
}

/// Makes new entries visible to the table walker before they are used.
fn publish() {
    // SAFETY: barriers only order memory accesses.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}

/// Walks root for va, following 1 GiB and 2 MiB blocks.
///
/// # Safety
/// root must be a valid hierarchy whose tables are all mapped at
/// hhdm + phys.
pub unsafe fn translate(root: PhysAddr, va: VirtAddr, hhdm: u64) -> Option<PhysAddr> {
    let mut table = root.0 & PTE_ADDR;
    for level in (0..4).rev() {
        // SAFETY: table is a page-table page of root's hierarchy (caller).
        let e = unsafe { entry(hhdm, table, index(va.0, level)).read_volatile() };
        if e & PTE_VALID == 0 {
            return None;
        }
        if level == 0 || (level < 3 && e & PTE_TABLE == 0) {
            let mask = (1u64 << (12 + 9 * level)) - 1;
            return Some(PhysAddr((e & PTE_ADDR & !mask) | (va.0 as u64 & mask)));
        }
        table = e & PTE_ADDR;
    }
    None
}

/// Maps one 4 KiB page. Missing tables come from alloc, which must return
/// zeroed, HHDM-mapped pages.
///
/// # Safety
/// As translate; also the new mapping must not alias memory in a way that
/// breaks the kernel.
pub unsafe fn map_4k(
    root: PhysAddr,
    va: VirtAddr,
    pa: PhysAddr,
    flags: u64,
    hhdm: u64,
    alloc: &mut dyn FnMut() -> Option<PhysAddr>,
) -> Result<(), MtStatus> {
    if va.0 & 0xFFF != 0 || pa.0 & !PTE_ADDR != 0 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let mut table = root.0 & PTE_ADDR;
    for level in (1..4).rev() {
        // SAFETY: table is a page-table page of root's hierarchy (caller).
        let p = unsafe { entry(hhdm, table, index(va.0, level)) };
        // SAFETY: as above.
        let mut e = unsafe { p.read_volatile() };
        if e & PTE_VALID != 0 && e & PTE_TABLE == 0 {
            return Err(MTOS_ERR_EXISTS);
        }
        if e & PTE_VALID == 0 {
            let t = alloc().ok_or(MTOS_ERR_NO_MEM)?;
            e = t.0 & PTE_ADDR | PTE_VALID | PTE_TABLE;
            // SAFETY: as above; t is a fresh zeroed table page.
            unsafe { p.write_volatile(e) };
        }
        table = e & PTE_ADDR;
    }
    // SAFETY: as above.
    let p = unsafe { entry(hhdm, table, index(va.0, 0)) };
    // SAFETY: as above.
    if unsafe { p.read_volatile() } & PTE_VALID != 0 {
        return Err(MTOS_ERR_EXISTS);
    }
    // SAFETY: as above.
    unsafe { p.write_volatile(pa.0 | flags | PTE_VALID | PTE_TABLE | PTE_AF) };
    publish();
    Ok(())
}

/// Clears and returns the 4 KiB leaf for va, if mapped.
///
/// # Safety
/// As translate; nothing may still use the page, and the caller flushes
/// the TLB.
pub unsafe fn unmap_4k(root: PhysAddr, va: VirtAddr, hhdm: u64) -> Option<PhysAddr> {
    let mut table = root.0 & PTE_ADDR;
    for level in (1..4).rev() {
        // SAFETY: table is a page-table page of root's hierarchy (caller).
        let e = unsafe { entry(hhdm, table, index(va.0, level)).read_volatile() };
        if e & PTE_VALID == 0 || e & PTE_TABLE == 0 {
            return None;
        }
        table = e & PTE_ADDR;
    }
    // SAFETY: as above.
    let p = unsafe { entry(hhdm, table, index(va.0, 0)) };
    // SAFETY: as above.
    let e = unsafe { p.read_volatile() };
    if e & PTE_VALID == 0 {
        return None;
    }
    // SAFETY: as above.
    unsafe { p.write_volatile(0) };
    Some(PhysAddr(e & PTE_ADDR))
}

/// Drops the bootloader's identity trampoline from TTBR0 and narrows TTBR0
/// to the user half. The kernel half stays in TTBR1, so root's own lower
/// slots (unused there) give TTBR0 an empty space until a user one comes.
///
/// # Safety
/// As translate; root is TTBR1's root, nothing may run from lower-half
/// addresses any more, and the caller flushes the TLB.
pub unsafe fn init_kernel(root: PhysAddr, hhdm: u64) {
    let table = root.0 & PTE_ADDR;
    for i in 0..256 {
        // SAFETY: root is a valid level-3 table in the HHDM (caller).
        unsafe { entry(hhdm, table, i).write_volatile(0) };
    }
    let mut tcr: u64;
    // SAFETY: reading TCR_EL1 has no side effects.
    unsafe { asm!("mrs {}, tcr_el1", out(reg) tcr, options(nomem, nostack, preserves_flags)) };
    tcr = tcr & !0x3F | T0SZ;
    // SAFETY: only TTBR0's size changes, and nothing runs below.
    unsafe { asm!("msr tcr_el1, {}", "msr ttbr0_el1, {}", "isb", in(reg) tcr, in(reg) table, options(nostack, preserves_flags)) };
}

pub fn prot_flags(p: Prot) -> u64 {
    let mut f = if p.device { PTE_DEVICE } else { PTE_NORMAL | PTE_SH_INNER };
    if !p.write {
        f |= PTE_RO;
    }
    // User pages are per address space (ASID 0, flushed on every switch);
    // kernel ones are global.
    if p.user {
        f |= PTE_USER | PTE_NG;
    }
    f |= match (p.exec, p.user) {
        (true, true) => PTE_PXN,
        (true, false) => PTE_UXN,
        (false, _) => PTE_PXN | PTE_UXN,
    };
    f
}

/// Hands the table pages below root to free, deepest first.
///
/// # Safety
/// root is a user root and no CPU uses it.
pub unsafe fn free_user(root: PhysAddr, hhdm: u64, free: &mut dyn FnMut(PhysAddr)) {
    // SAFETY: root's lower half holds only tables built by map_4k (caller).
    unsafe { free_tables(root.0 & PTE_ADDR, 3, 0..256, hhdm, free) };
}

/// # Safety
/// table is a level-`level` table whose entries in range are user tables.
unsafe fn free_tables(table: u64, level: u32, range: core::ops::Range<usize>, hhdm: u64, free: &mut dyn FnMut(PhysAddr)) {
    for i in range {
        // SAFETY: table is a page-table page (caller).
        let e = unsafe { entry(hhdm, table, i).read_volatile() };
        if e & PTE_VALID == 0 {
            continue;
        }
        if level > 1 {
            // SAFETY: e points at a lower-level user table.
            unsafe { free_tables(e & PTE_ADDR, level - 1, 0..512, hhdm, free) };
        }
        free(PhysAddr(e & PTE_ADDR));
    }
}
