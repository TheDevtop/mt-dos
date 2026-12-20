// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 4-level page tables, reached through the HHDM.

use base_abi::{MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MtStatus};
use mtoskrnl_hal_core::{PhysAddr, Prot, VirtAddr};

pub const PTE_P: u64 = 1 << 0;
pub const PTE_W: u64 = 1 << 1;
pub const PTE_U: u64 = 1 << 2;
pub const PTE_PWT: u64 = 1 << 3;
pub const PTE_PCD: u64 = 1 << 4;
pub const PTE_PS: u64 = 1 << 7;
pub const PTE_G: u64 = 1 << 8;
pub const PTE_NX: u64 = 1 << 63;
pub const PTE_ADDR: u64 = 0x000F_FFFF_FFFF_F000;

fn index(va: usize, level: u32) -> usize {
    va >> (12 + 9 * level) & 0x1FF
}

/// # Safety
/// hhdm + table must be a mapped page-table page.
unsafe fn entry(hhdm: u64, table: u64, i: usize) -> *mut u64 {
    (hhdm + table + 8 * i as u64) as *mut u64
}

/// Walks root for va, following 1 GiB and 2 MiB leaves.
///
/// # Safety
/// root must be a valid page-table hierarchy whose tables are all mapped at
/// hhdm + phys.
pub unsafe fn translate(root: PhysAddr, va: VirtAddr, hhdm: u64) -> Option<PhysAddr> {
    let mut table = root.0 & PTE_ADDR;
    for level in (0..4).rev() {
        // SAFETY: table is a page-table page of root's hierarchy (caller).
        let e = unsafe { entry(hhdm, table, index(va.0, level)).read_volatile() };
        if e & PTE_P == 0 {
            return None;
        }
        if level == 0 || (level < 3 && e & PTE_PS != 0) {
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
/// breaks the kernel, and the caller flushes the TLB if va was mapped before.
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
    // A user page needs U on every level above it too.
    let user = flags & PTE_U;
    let mut table = root.0 & PTE_ADDR;
    for level in (1..4).rev() {
        // SAFETY: table is a page-table page of root's hierarchy (caller).
        let p = unsafe { entry(hhdm, table, index(va.0, level)) };
        // SAFETY: as above.
        let mut e = unsafe { p.read_volatile() };
        if e & PTE_P != 0 && e & PTE_PS != 0 {
            return Err(MTOS_ERR_EXISTS);
        }
        if e & PTE_P == 0 {
            let t = alloc().ok_or(MTOS_ERR_NO_MEM)?;
            e = t.0 & PTE_ADDR | PTE_P | PTE_W | user;
            // SAFETY: as above; t is a fresh zeroed table page.
            unsafe { p.write_volatile(e) };
        } else if e & user != user {
            e |= user;
            // SAFETY: as above.
            unsafe { p.write_volatile(e) };
        }
        table = e & PTE_ADDR;
    }
    // SAFETY: as above.
    let p = unsafe { entry(hhdm, table, index(va.0, 0)) };
    // SAFETY: as above.
    if unsafe { p.read_volatile() } & PTE_P != 0 {
        return Err(MTOS_ERR_EXISTS);
    }
    // SAFETY: as above.
    unsafe { p.write_volatile(pa.0 | flags | PTE_P) };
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
        if e & PTE_P == 0 || e & PTE_PS != 0 {
            return None;
        }
        table = e & PTE_ADDR;
    }
    // SAFETY: as above.
    let p = unsafe { entry(hhdm, table, index(va.0, 0)) };
    // SAFETY: as above.
    let e = unsafe { p.read_volatile() };
    if e & PTE_P == 0 {
        return None;
    }
    // SAFETY: as above.
    unsafe { p.write_volatile(0) };
    Some(PhysAddr(e & PTE_ADDR))
}

/// Clears the lower half of root and fills every empty upper-half slot
/// with a fresh table.
///
/// # Safety
/// As translate; nothing may run from lower-half addresses any more, and
/// the caller flushes the TLB.
pub unsafe fn init_kernel(root: PhysAddr, hhdm: u64, alloc: &mut dyn FnMut() -> Option<PhysAddr>) -> Result<(), MtStatus> {
    let table = root.0 & PTE_ADDR;
    for i in 0..512 {
        // SAFETY: root is a valid PML4 in the HHDM (caller).
        let p = unsafe { entry(hhdm, table, i) };
        if i < 256 {
            // SAFETY: as above.
            unsafe { p.write_volatile(0) };
            continue;
        }
        // SAFETY: as above.
        if unsafe { p.read_volatile() } & PTE_P == 0 {
            let t = alloc().ok_or(MTOS_ERR_NO_MEM)?;
            // SAFETY: as above; t is a fresh zeroed table page.
            unsafe { p.write_volatile(t.0 & PTE_ADDR | PTE_P | PTE_W) };
        }
    }
    Ok(())
}

pub fn prot_flags(p: Prot) -> u64 {
    let mut f = 0;
    if p.write {
        f |= PTE_W;
    }
    if !p.exec {
        f |= PTE_NX;
    }
    if p.user {
        f |= PTE_U;
    }
    if p.device {
        f |= PTE_PCD | PTE_PWT;
    }
    f
}

/// Copies the kernel half of kernel_root into the fresh root.
///
/// # Safety
/// Both roots are PML4 pages in the HHDM; root is unused and zeroed.
pub unsafe fn init_user(root: PhysAddr, kernel_root: PhysAddr, hhdm: u64) {
    for i in 256..512 {
        // SAFETY: both are page-table pages (caller).
        unsafe { entry(hhdm, root.0, i).write_volatile(entry(hhdm, kernel_root.0, i).read_volatile()) };
    }
}

/// Hands the lower-half table pages below root to free, deepest first.
///
/// # Safety
/// root came from init_user and no CPU uses it.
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
        if e & PTE_P == 0 {
            continue;
        }
        if level > 1 {
            // SAFETY: e points at a lower-level user table.
            unsafe { free_tables(e & PTE_ADDR, level - 1, 0..512, hhdm, free) };
        }
        free(PhysAddr(e & PTE_ADDR));
    }
}
