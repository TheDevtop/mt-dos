// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! User address spaces: VADs (reserved ranges and views of sections),
//! image mapping, and the mtos.dll and ring section registries.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod section;
mod vad;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT, MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MTOS_PROT_EXEC,
    MTOS_PROT_WRITE, MTOS_PROT_READ, MtStatus,
};
use mtoskrnl_hal_core::{PhysAddr, Prot, USER_VA_END, VirtAddr};
use mtoskrnl_ke_ts::Mutex;
use mtoskrnl_ke_vm as vm;

pub use section::{BackingPager, Image, Mem, PAGE, Section, Seg, mtdll, register_ring, set_mtdll, unregister_ring, valid_prot};
use vad::{Kind, Vad, Vads};

/// The lowest user address handed out; below it stays unmapped.
pub const USER_BASE: usize = 0x1_0000;
pub const USER_TOP: usize = USER_VA_END - PAGE;

fn hal_prot(prot: u32) -> Prot {
    Prot { write: prot & MTOS_PROT_WRITE != 0, exec: prot & MTOS_PROT_EXEC != 0, user: true, device: false }
}

fn page_range(addr: usize, len: usize) -> Result<(usize, usize), MtStatus> {
    let end = addr.checked_add(len).ok_or(MTOS_ERR_INVALID_ARG)?;
    if len == 0 || addr % PAGE != 0 || len % PAGE != 0 || addr < USER_BASE || end > USER_TOP {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    Ok((addr, end))
}

pub struct AddressSpace {
    root: PhysAddr,
    // Rank 40 (mtoskrnl-design.md §4.1).
    vads: Mutex<Vads>,
}

impl AddressSpace {
    pub fn new() -> Result<Arc<AddressSpace>, MtStatus> {
        Ok(Arc::new(AddressSpace { root: vm::new_space()?, vads: Mutex::new(40, Vads::new()) }))
    }

    pub fn root(&self) -> PhysAddr {
        self.root
    }

    fn map_pages(&self, start: usize, v: &Vad) -> Result<(), MtStatus> {
        let Kind::View { section, page, prot } = &v.kind else {
            return Ok(());
        };
        let p = Prot { device: section.mem() == Mem::Device, ..hal_prot(*prot) };
        for i in 0..v.len / PAGE {
            let va = VirtAddr(start + i * PAGE);
            // SAFETY: root is this space's; the frame belongs to a section
            // the VAD keeps alive while mapped, or is a device's.
            if let Err(e) = unsafe { vm::map_user(self.root, va, section.frame(page + i), p) } {
                self.unmap_pages(start, &Vad { len: i * PAGE, kind: v.kind.clone() });
                return Err(e);
            }
        }
        Ok(())
    }

    fn unmap_pages(&self, start: usize, v: &Vad) {
        if let Kind::View { .. } = v.kind {
            for i in 0..v.len / PAGE {
                // SAFETY: the kernel never holds on to user pages.
                unsafe { vm::unmap_user(self.root, VirtAddr(start + i * PAGE)) };
            }
        }
    }

    /// Reserves len bytes of address space aligned to align without
    /// committing memory (13A).
    pub fn reserve(&self, len: usize, align: usize) -> Result<usize, MtStatus> {
        if len == 0 || !align.is_power_of_two() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MTOS_ERR_INVALID_ARG)?;
        let mut v = self.vads.lock();
        let a = v.find_gap(len, align.max(PAGE), USER_BASE, USER_TOP).ok_or(MTOS_ERR_NO_MEM)?;
        v.insert(a, Vad { len, kind: Kind::Reserved });
        Ok(a)
    }

    /// Maps len bytes of section from offset with prot, at desired (inside
    /// a reserved range or unused space) or wherever there is room. A
    /// writable view of a file section gets its own copy of the pages.
    pub fn map(&self, section: &Arc<Section>, offset: u64, len: usize, prot: u32, desired: Option<usize>) -> Result<usize, MtStatus> {
        if !valid_prot(prot) || offset % PAGE as u64 != 0 || len == 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MTOS_ERR_INVALID_ARG)?;
        let first = usize::try_from(offset / PAGE as u64).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let n = len / PAGE;
        if first.checked_add(n).is_none_or(|e| e > section.pages()) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if prot & MTOS_PROT_WRITE != 0 && section.prot() & MTOS_PROT_WRITE == 0 {
            return Err(MTOS_ERR_ACCESS);
        }
        let (sec, page) = if prot & MTOS_PROT_WRITE != 0 && section.is_file() {
            (section.copy(first, n)?, 0)
        } else {
            (section.clone(), first)
        };
        let view = Vad { len, kind: Kind::View { section: sec, page, prot } };

        let mut v = self.vads.lock();
        let (addr, reserved) = match desired {
            Some(a) => {
                let (a, end) = page_range(a, len)?;
                if v.within_reserved(a, end) {
                    (a, v.carve(a, end))
                } else if v.is_free(a, end) {
                    (a, Vec::new())
                } else {
                    return Err(MTOS_ERR_EXISTS);
                }
            }
            None => (v.find_gap(len, PAGE, USER_BASE, USER_TOP).ok_or(MTOS_ERR_NO_MEM)?, Vec::new()),
        };
        if let Err(e) = self.map_pages(addr, &view) {
            for (s, r) in reserved {
                v.insert(s, r);
            }
            return Err(e);
        }
        v.insert(addr, view);
        Ok(addr)
    }

    /// Unmaps [addr, addr+len): views and reservations alike, splitting
    /// any that straddle the edges.
    pub fn unmap(&self, addr: usize, len: usize) -> Result<(), MtStatus> {
        let (a, end) = page_range(addr, len)?;
        let gone = self.vads.lock().carve(a, end);
        for (s, v) in &gone {
            self.unmap_pages(*s, v);
        }
        Ok(())
    }

    /// Changes the protection of views covering [addr, addr+len) exactly.
    /// Making a file view writable gives it a private copy.
    pub fn protect(&self, addr: usize, len: usize, prot: u32) -> Result<(), MtStatus> {
        let (a, end) = page_range(addr, len)?;
        if !valid_prot(prot) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let mut v = self.vads.lock();
        let parts = v.overlapping(a, end);
        let mut at = a;
        for (s, vad) in &parts {
            let Kind::View { section, .. } = &vad.kind else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            if (*s).max(a) != at {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            if prot & MTOS_PROT_WRITE != 0 && section.prot() & MTOS_PROT_WRITE == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            at = (s + vad.len).min(end);
        }
        if at != end {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        for (s, old) in v.carve(a, end) {
            let Kind::View { section, page, .. } = &old.kind else {
                unreachable!("mm: checked views only");
            };
            let (section, page) = if prot & MTOS_PROT_WRITE != 0 && section.is_file() {
                match section.copy(*page, old.len / PAGE) {
                    Ok(c) => (c, 0),
                    Err(e) => {
                        v.insert(s, old);
                        return Err(e);
                    }
                }
            } else {
                (section.clone(), *page)
            };
            let new = Vad { len: old.len, kind: Kind::View { section, page, prot } };
            self.unmap_pages(s, &old);
            if let Err(e) = self.map_pages(s, &new) {
                // The old pages are gone; leave the range empty, not wrong.
                return Err(e);
            }
            v.insert(s, new);
        }
        Ok(())
    }

    /// Maps the device registers at [pa, pa + len) read-write and
    /// uncached. pa is page-aligned; the caller has checked it is not RAM.
    pub fn map_device(&self, pa: u64, len: usize) -> Result<usize, MtStatus> {
        let s = Section::device(pa, len as u64)?;
        self.map(&s, 0, len, MTOS_PROT_READ | MTOS_PROT_WRITE, None)
    }

    /// Maps len bytes of zeroed, physically contiguous memory below
    /// max_phys read-write: (address, physical address).
    pub fn alloc_dma(&self, len: usize, max_phys: u64) -> Result<(usize, u64), MtStatus> {
        let s = Section::dma(len as u64, max_phys)?;
        let pa = s.frame(0).0;
        Ok((self.map(&s, 0, len, MTOS_PROT_READ | MTOS_PROT_WRITE, None)?, pa))
    }

    /// Writes [addr, addr+len) of DMA views back for the device, or drops
    /// the CPU's view of it for what the device wrote.
    pub fn sync_dma(&self, addr: usize, len: usize, to_device: bool) -> Result<(), MtStatus> {
        let end = addr.checked_add(len).ok_or(MTOS_ERR_INVALID_ARG)?;
        if len == 0 {
            return Ok(());
        }
        let v = self.vads.lock();
        let (a, b) = (addr & !(PAGE - 1), end.next_multiple_of(PAGE));
        let parts = v.overlapping(a, b);
        let mut at = addr;
        for (s, vad) in &parts {
            let Kind::View { section, .. } = &vad.kind else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            if section.mem() != Mem::Dma || *s > at {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            at = (s + vad.len).min(end);
        }
        if at != end {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        // A DMA section's frames are one run, so its HHDM alias is too.
        for (s, vad) in &parts {
            let Kind::View { section, page, .. } = &vad.kind else {
                continue;
            };
            let (lo, hi) = (addr.max(*s), end.min(s + vad.len));
            let va = vm::frame_ptr(section.frame(*page)) as usize + (lo - s);
            vm::dma_sync(VirtAddr(va), hi - lo, to_device);
        }
        Ok(())
    }

    /// (address space claimed, of it mapped to frames), in bytes.
    pub fn usage(&self) -> (usize, usize) {
        self.vads.lock().usage()
    }

    /// Maps the whole of ring section id read-write.
    pub fn map_ring(&self, id: u64) -> Result<(usize, usize), MtStatus> {
        let s = section::ring(id).ok_or(MTOS_ERR_INVALID_ARG)?;
        let len = s.pages() * PAGE;
        Ok((self.map(&s, 0, len, MTOS_PROT_READ | MTOS_PROT_WRITE, None)?, len))
    }

    /// Writes data at va into the frames of the views there, whatever their
    /// protection: for the kernel building a new process.
    pub fn write(&self, va: usize, data: &[u8]) -> Result<(), MtStatus> {
        let v = self.vads.lock();
        let mut done = 0;
        while done < data.len() {
            let at = va.checked_add(done).ok_or(MTOS_ERR_INVALID_ARG)?;
            let (s, vad) = v.at(at).ok_or(MTOS_ERR_INVALID_ARG)?;
            let Kind::View { section, page, .. } = &vad.kind else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            let off = at - s;
            let n = (PAGE - at % PAGE).min(data.len() - done);
            section.write(page + off / PAGE, at % PAGE, &data[done..done + n]);
            done += n;
        }
        Ok(())
    }

    /// Maps img's segments into a fresh reservation and returns its base.
    pub fn map_image(&self, img: &Image) -> Result<usize, MtStatus> {
        let p = PAGE as u64;
        let min = img.segs.iter().map(|s| s.vaddr / p * p).min().ok_or(MTOS_ERR_BAD_FORMAT)?;
        let mut max = 0;
        for s in &img.segs {
            let end = s.vaddr.checked_add(s.memsz).ok_or(MTOS_ERR_BAD_FORMAT)?;
            max = max.max(end.next_multiple_of(p));
            // Zeroing a bss tail means writing to it.
            if s.memsz > s.filesz && s.prot & MTOS_PROT_WRITE == 0 || s.filesz > s.memsz {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
        }
        let span = usize::try_from(max - min).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
        let base = self.reserve(span, PAGE)?;
        let r = self.map_segs(img, base, min);
        if r.is_err() {
            let _ = self.unmap(base, span);
        }
        r.map(|_| base)
    }

    fn map_segs(&self, img: &Image, base: usize, min: u64) -> Result<(), MtStatus> {
        let p = PAGE as u64;
        for s in &img.segs {
            let va0 = base + (s.vaddr / p * p - min) as usize;
            let mut file_end = va0;
            if s.filesz > 0 {
                let off0 = s.offset / p * p;
                let len = (s.offset + s.filesz - off0).next_multiple_of(p) as usize;
                self.map(&img.section, off0, len, s.prot, Some(va0))?;
                file_end = va0 + len;
                let bss = base + (s.vaddr - min + s.filesz) as usize;
                if s.memsz > s.filesz && bss < file_end {
                    self.write(bss, &vec![0; file_end - bss])?;
                }
            }
            let mem_end = base + ((s.vaddr + s.memsz).next_multiple_of(p) - min) as usize;
            if mem_end > file_end {
                let z = Section::anon((mem_end - file_end) as u64, s.prot)?;
                self.map(&z, 0, mem_end - file_end, s.prot, Some(file_end))?;
            }
        }
        Ok(())
    }

}

/// Freeing the space frees its page tables. Whoever drops the last
/// reference must have left it first: mtoskrnl-ps has every thread switch to
/// the kernel root (mtoskrnl_ke_ts::leave_user_space) before letting go.
impl Drop for AddressSpace {
    fn drop(&mut self) {
        let gone = self.vads.lock().carve(USER_BASE, USER_TOP);
        for (s, v) in &gone {
            self.unmap_pages(*s, v);
        }
        // SAFETY: nothing runs on root any more (see above).
        unsafe { vm::free_space(self.root) };
    }
}
