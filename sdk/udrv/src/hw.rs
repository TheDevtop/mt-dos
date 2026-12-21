// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A device's registers and DMA memory, mapped by the kernel into this
//! process and unmapped on drop. Accesses are bounds-checked: a bad
//! offset is a bug in the driver and panics.

use core::ffi::c_void;
use core::ptr::{self, read_volatile, write_volatile};

use base_abi::{MTOS_OK, MtStatus};

const PAGE: u64 = 4096;

#[link(name = "mtos.dll", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn MtMapDevice(phys: u64, len: usize, out_addr: *mut *mut c_void) -> MtStatus;
    fn MtAllocDma(len: usize, max_phys: u64, out_addr: *mut *mut c_void, out_phys: *mut u64) -> MtStatus;
    safe fn MtSyncDma(addr: *mut c_void, len: usize, to_device: u32) -> MtStatus;
    fn MtUnmapView(addr: *mut c_void, len: usize) -> MtStatus;
}

fn ok(s: MtStatus) -> Result<(), MtStatus> {
    if s == MTOS_OK { Ok(()) } else { Err(s) }
}

/// A device's register window, mapped uncached.
pub struct Mmio {
    // The mapping, whole pages, and the window's offset and length in it.
    map: *mut u8,
    map_len: usize,
    off: usize,
    len: usize,
}

impl Mmio {
    /// Maps the len bytes of registers at phys (not RAM).
    pub fn map(phys: u64, len: usize) -> Result<Mmio, MtStatus> {
        let page = phys & !(PAGE - 1);
        let off = (phys - page) as usize;
        let map_len = (off + len).next_multiple_of(PAGE as usize);
        let mut va = ptr::null_mut();
        // SAFETY: va is a live local the call writes.
        ok(unsafe { MtMapDevice(page, map_len, &mut va) })?;
        Ok(Mmio { map: va as *mut u8, map_len, off, len })
    }

    fn at(&self, off: usize, width: usize) -> *mut u8 {
        assert!(off % width == 0 && off + width <= self.len, "mmio: offset {off:#x} outside {:#x}", self.len);
        // SAFETY: off + width is inside the window, which the mapping holds.
        unsafe { self.map.add(self.off + off) }
    }

    pub fn read32(&self, off: usize) -> u32 {
        // SAFETY: at checked the offset; the mapping lives as long as self.
        unsafe { read_volatile(self.at(off, 4) as *const u32) }
    }

    pub fn write32(&self, off: usize, v: u32) {
        // SAFETY: as read32.
        unsafe { write_volatile(self.at(off, 4) as *mut u32, v) }
    }

    pub fn read8(&self, off: usize) -> u8 {
        // SAFETY: as read32.
        unsafe { read_volatile(self.at(off, 1)) }
    }

    pub fn write8(&self, off: usize, v: u8) {
        // SAFETY: as read32.
        unsafe { write_volatile(self.at(off, 1), v) }
    }
}

impl Drop for Mmio {
    fn drop(&mut self) {
        // SAFETY: the mapping is ours and nothing refers to it after drop.
        let _ = unsafe { MtUnmapView(self.map as *mut c_void, self.map_len) };
    }
}

/// Physically contiguous, zeroed memory a device reaches at phys(). The
/// CPU's caches may not be coherent with the device: sync_to_device after
/// writing what the device reads, sync_from_device before reading what it
/// wrote. While the device owns the memory the driver leaves it alone.
pub struct Dma {
    va: *mut u8,
    phys: u64,
    len: usize,
}

impl Dma {
    /// len bytes ending below max_phys (and below what the platform's DMA
    /// reaches).
    pub fn alloc(len: usize, max_phys: u64) -> Result<Dma, MtStatus> {
        let (mut va, mut phys) = (ptr::null_mut(), 0);
        // SAFETY: va and phys are live locals the call writes.
        ok(unsafe { MtAllocDma(len, max_phys, &mut va, &mut phys) })?;
        Ok(Dma { va: va as *mut u8, phys, len })
    }

    pub fn phys(&self) -> u64 {
        self.phys
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn at(&self, off: usize, n: usize) -> *mut u8 {
        assert!(off.checked_add(n).is_some_and(|e| e <= self.len), "dma: {n} bytes at {off:#x} outside {:#x}", self.len);
        // SAFETY: off + n is inside the block.
        unsafe { self.va.add(off) }
    }

    pub fn read32(&self, off: usize) -> u32 {
        assert!(off % 4 == 0, "dma: unaligned {off:#x}");
        // SAFETY: at checked the range; the block lives as long as self.
        unsafe { read_volatile(self.at(off, 4) as *const u32) }
    }

    pub fn write32(&self, off: usize, v: u32) {
        assert!(off % 4 == 0, "dma: unaligned {off:#x}");
        // SAFETY: as read32.
        unsafe { write_volatile(self.at(off, 4) as *mut u32, v) }
    }

    /// Copies out.len() bytes at off out of the block.
    pub fn read(&self, off: usize, out: &mut [u8]) {
        let p = self.at(off, out.len());
        // SAFETY: as read32; out is a distinct slice of ours.
        unsafe { ptr::copy_nonoverlapping(p, out.as_mut_ptr(), out.len()) }
    }

    /// Copies data into the block at off.
    pub fn write(&self, off: usize, data: &[u8]) {
        let p = self.at(off, data.len());
        // SAFETY: as read.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), p, data.len()) }
    }

    pub fn sync_to_device(&self, off: usize, len: usize) -> Result<(), MtStatus> {
        ok(MtSyncDma(self.at(off, len) as *mut c_void, len, 1))
    }

    pub fn sync_from_device(&self, off: usize, len: usize) -> Result<(), MtStatus> {
        ok(MtSyncDma(self.at(off, len) as *mut c_void, len, 0))
    }
}

impl Drop for Dma {
    // A device still writing here after this writes into memory that is no
    // longer the driver's (32A): stop it first.
    fn drop(&mut self) {
        // SAFETY: the block is ours and nothing refers to it after drop.
        let _ = unsafe { MtUnmapView(self.va as *mut c_void, self.len.next_multiple_of(PAGE as usize)) };
    }
}
