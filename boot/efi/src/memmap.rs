// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UEFI memory map: ExitBootServices retry loop and conversion into
//! sorted, coalesced BootMemoryRegions.

use base_bootabi::{BootMemoryKind, BootMemoryRegion};

use crate::uefi::*;
use crate::{Fail, Mem, Pages, PAGE};

pub struct Map {
    buf: Pages,
    cap: usize,
    size: usize,
    desc_size: usize,
}

/// A loader-owned LoaderData range and what the kernel should call it.
#[derive(Clone, Copy)]
pub struct Known {
    pub start: u64,
    pub end: u64,
    pub kind: BootMemoryKind,
}

impl Map {
    /// Allocates a buffer with room for the current map plus headroom for
    /// the allocations still to come, and fills it.
    pub fn new(mem: &Mem) -> Result<Map, Fail> {
        let (mut size, mut key, mut ds, mut ver) = (0usize, 0usize, 0usize, 0u32);
        (mem.bs.get_memory_map)(&mut size, core::ptr::null_mut(), &mut key, &mut ds, &mut ver);
        if ds < core::mem::size_of::<MemoryDescriptor>() {
            return Err(("bad memory descriptor size", ds as u64));
        }
        let cap = size + 32 * ds;
        let buf = mem.alloc(cap as u64)?;
        let mut m = Map { buf, cap, size: 0, desc_size: ds };
        m.refresh(mem)?;
        Ok(m)
    }

    fn get(&mut self, mem: &Mem) -> Result<usize, Fail> {
        let (mut key, mut ver) = (0usize, 0u32);
        self.size = self.cap;
        let st = (mem.bs.get_memory_map)(&mut self.size, self.buf.phys as *mut u8, &mut key, &mut self.desc_size, &mut ver);
        if st != SUCCESS {
            return Err(("GetMemoryMap failed", st as u64));
        }
        Ok(key)
    }

    pub fn refresh(&mut self, mem: &Mem) -> Result<(), Fail> {
        self.get(mem).map(|_| ())
    }

    /// Exits boot services. Nothing may print or allocate between the
    /// GetMemoryMap and ExitBootServices calls, so neither happens here.
    pub fn exit(&mut self, mem: &Mem, image: Handle) -> Result<(), Fail> {
        for _ in 0..3 {
            let key = self.get(mem)?;
            let st = (mem.bs.exit_boot_services)(image, key);
            if st == SUCCESS {
                return Ok(());
            }
            if st != INVALID_PARAMETER {
                return Err(("ExitBootServices failed", st as u64));
            }
        }
        Err(("ExitBootServices retries exhausted", INVALID_PARAMETER as u64))
    }

    pub fn len(&self) -> usize {
        self.size / self.desc_size
    }

    pub fn desc(&self, i: usize) -> MemoryDescriptor {
        let p = (self.buf.phys as usize + i * self.desc_size) as *const MemoryDescriptor;
        // SAFETY: i < len(), so the descriptor lies inside the buffer the
        // firmware filled; read_unaligned because desc_size need not keep
        // alignment.
        unsafe { p.read_unaligned() }
    }

    /// Bytes of RAM the firmware reports (everything but MMIO and reserved).
    pub fn ram_bytes(&self) -> u64 {
        (0..self.len())
            .map(|i| self.desc(i))
            .filter(|d| kind_of(d.kind) != BootMemoryKind::Reserved)
            .map(|d| d.pages * PAGE)
            .sum()
    }
}

fn kind_of(t: u32) -> BootMemoryKind {
    match t {
        CONVENTIONAL_MEMORY => BootMemoryKind::Usable,
        LOADER_CODE | BOOT_SERVICES_CODE | BOOT_SERVICES_DATA | LOADER_DATA => BootMemoryKind::BootReclaimable,
        ACPI_RECLAIM_MEMORY => BootMemoryKind::FirmwareData,
        ACPI_MEMORY_NVS | RUNTIME_SERVICES_CODE | RUNTIME_SERVICES_DATA => BootMemoryKind::FirmwareRuntime,
        _ => BootMemoryKind::Reserved,
    }
}

struct Out<'a> {
    r: &'a mut [BootMemoryRegion],
    n: usize,
}

impl Out<'_> {
    fn push(&mut self, start: u64, end: u64, kind: BootMemoryKind) -> Result<(), Fail> {
        if start >= end {
            return Ok(());
        }
        let slot = self.r.get_mut(self.n).ok_or(("memory map overflow", self.n as u64))?;
        *slot = BootMemoryRegion { phys_start: start, page_count: (end - start) / PAGE, kind: kind as u32, attrs: 0 };
        self.n += 1;
        Ok(())
    }
}

/// Converts the final map into out and returns the region count. LoaderData
/// is split along known (sorted, disjoint) ranges.
pub fn normalize(m: &Map, known: &[Known], out: &mut [BootMemoryRegion]) -> Result<usize, Fail> {
    let mut o = Out { r: out, n: 0 };
    for i in 0..m.len() {
        let d = m.desc(i);
        let Some(end) = d.pages.checked_mul(PAGE).and_then(|n| d.phys.checked_add(n)) else {
            continue;
        };
        if d.kind != LOADER_DATA {
            o.push(d.phys, end, kind_of(d.kind))?;
            continue;
        }
        let mut cur = d.phys;
        for k in known {
            if k.end <= cur || k.start >= end {
                continue;
            }
            o.push(cur, k.start.max(cur), BootMemoryKind::BootReclaimable)?;
            cur = k.end.min(end);
            o.push(k.start.max(d.phys), cur, k.kind)?;
        }
        o.push(cur, end, BootMemoryKind::BootReclaimable)?;
    }
    let r = &mut o.r[..o.n];
    r.sort_unstable_by_key(|r| r.phys_start);
    let mut n = 0;
    for i in 0..r.len() {
        if n > 0 {
            let p = r[n - 1];
            if p.kind == r[i].kind && p.phys_start + p.page_count * PAGE == r[i].phys_start {
                r[n - 1].page_count += r[i].page_count;
                continue;
            }
        }
        r[n] = r[i];
        n += 1;
    }
    Ok(n)
}
