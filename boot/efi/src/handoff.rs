// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Kernel page tables and the BootInfo the kernel receives.

use dos_boot_abi::{
    BOOT_STACK_SIZE, BOOT_STACK_TOP, BootMemoryKind, BootMemoryRegion, HHDM_BASE, KERNEL_VIRT_BASE, MMIO_BASE,
};

use crate::arch;
use crate::loader::Kernel;
use crate::{Fail, PAGE, Pages};

const MB2: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr {
    Code,
    RoData,
    Data,
    Framebuffer,
    Device,
}

/// Page-table pages carved from one preallocated, identity-mapped pool.
pub struct Tables {
    pool: Pages,
    used: u64,
}

impl Tables {
    pub fn new(pool: Pages) -> Tables {
        Tables { pool, used: 0 }
    }

    pub fn alloc(&mut self) -> Result<u64, Fail> {
        if (self.used + 1) * PAGE > self.pool.len {
            return Err(("page-table pool exhausted", self.used));
        }
        let pa = self.pool.phys + self.used * PAGE;
        self.used += 1;
        // Pool pages were zeroed when allocated.
        Ok(pa)
    }

    // The entry for va at level (0 = 4 KiB, 1 = 2 MiB), creating tables
    // above it.
    fn slot(&mut self, root: u64, va: u64, level: u32) -> Result<*mut u64, Fail> {
        let mut table = root;
        for l in (level + 1..4).rev() {
            let p = (table + 8 * (va >> (12 + 9 * l) & 0x1FF)) as *mut u64;
            // SAFETY: table is a pool page (identity-mapped, page-sized) and
            // the index is below 512.
            let e = unsafe { p.read() };
            table = if arch::is_present(e) {
                if arch::is_block(e, l) {
                    return Err(("mapping collides with a large page", va));
                }
                arch::entry_addr(e)
            } else {
                let t = self.alloc()?;
                // SAFETY: as above.
                unsafe { p.write(arch::table_entry(t)) };
                t
            };
        }
        Ok((table + 8 * (va >> (12 + 9 * level) & 0x1FF)) as *mut u64)
    }

    /// Maps [va, va+len) to [pa, pa+len), using 2 MiB leaves where allowed
    /// and aligned. All three must be page multiples.
    pub fn map(&mut self, root: u64, va: u64, pa: u64, len: u64, attr: Attr, large: bool) -> Result<(), Fail> {
        let mut off = 0;
        while off < len {
            let (v, p) = (va + off, pa + off);
            let level = if large && v % MB2 == 0 && p % MB2 == 0 && len - off >= MB2 { 1 } else { 0 };
            let e = self.slot(root, v, level)?;
            // SAFETY: slot returned an entry inside a pool page.
            unsafe {
                if arch::is_present(e.read()) {
                    return Err(("address mapped twice", v));
                }
                e.write(arch::leaf_entry(p, attr, level));
            }
            off += if level == 1 { MB2 } else { PAGE };
        }
        Ok(())
    }
}

fn is_ram(kind: u32) -> bool {
    kind != BootMemoryKind::Reserved as u32
}

/// Everything the kernel's page tables must cover.
pub struct Layout<'a> {
    pub kernel: &'a Kernel,
    pub stack: &'a Pages,
    pub regions: &'a [BootMemoryRegion],
    pub mmio: &'a [(u64, u64, Attr)],
}

/// Builds the tables and returns (low root, high root); on amd64 they are
/// the same PML4.
pub fn build(t: &mut Tables, l: &Layout) -> Result<(u64, u64), Fail> {
    let hi = t.alloc()?;
    let lo = if arch::split_roots() { t.alloc()? } else { hi };

    let k = l.kernel;
    for s in &k.segs[..k.nsegs] {
        let start = s.vaddr & !(PAGE - 1);
        let end = (s.vaddr + s.memsz).next_multiple_of(PAGE);
        t.map(hi, KERNEL_VIRT_BASE + start, k.image.phys + start, end - start, s.attr, false)?;
    }
    t.map(hi, BOOT_STACK_TOP - BOOT_STACK_SIZE, l.stack.phys, BOOT_STACK_SIZE, Attr::Data, false)?;
    for r in l.regions.iter().filter(|r| is_ram(r.kind)) {
        t.map(hi, HHDM_BASE + r.phys_start, r.phys_start, r.page_count * PAGE, Attr::Data, true)?;
    }
    for &(phys, len, attr) in l.mmio {
        let start = phys & !(PAGE - 1);
        let end = (phys + len).next_multiple_of(PAGE);
        t.map(hi, MMIO_BASE + start, start, end - start, attr, true)?;
    }
    let tramp = arch::enter_page();
    t.map(lo, tramp, tramp, PAGE, Attr::Code, false)?;
    Ok((lo, hi))
}
