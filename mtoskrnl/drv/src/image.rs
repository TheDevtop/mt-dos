// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A sys-*.sys image in the driver window. It is built in fresh frames
//! through the HHDM (copied, .bss zeroed, relocated) and only then mapped,
//! each page with its segment's protection: no page is ever writable and
//! executable (W^X), and the slot's first and last pages stay unmapped.

use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_NO_MEM, MtStatus};
use base_rtl::elf64::{DT_RELA, DT_RELAENT, DT_RELASZ, Elf64, PF_W, PF_X, PT_LOAD, Phdr};
use mtoskrnl_hal_core::{PhysAddr, Prot, VirtAddr, cpu};
use mtoskrnl_ke_vm as vm;

pub const PAGE: usize = 4096;
// The largest image loaded.
const IMAGE_MAX: usize = 256 * 1024 * 1024;

#[cfg(target_arch = "x86_64")]
const R_RELATIVE: u32 = 8;
#[cfg(target_arch = "aarch64")]
const R_RELATIVE: u32 = 1027;
const RELA_LEN: u64 = 24;

pub struct Image {
    /// Where the image's vaddr 0 lands.
    pub base: usize,
    // The image's first page (the slot's second) and its frames, one per
    // page; None for pages no segment covers.
    start: usize,
    frames: Vec<Option<PhysAddr>>,
}

/// The pages [lo, hi) the image's segments cover.
pub fn span(elf: &Elf64) -> Result<(u64, u64), MtStatus> {
    let loads = || elf.segments().filter(|p| p.p_type == PT_LOAD);
    let lo = loads().map(|p| p.p_vaddr).min().ok_or(MTOS_ERR_BAD_FORMAT)? / PAGE as u64 * PAGE as u64;
    let hi = loads().map(|p| p.p_vaddr + p.p_memsz).max().ok_or(MTOS_ERR_BAD_FORMAT)?;
    let hi = hi.checked_next_multiple_of(PAGE as u64).ok_or(MTOS_ERR_BAD_FORMAT)?;
    if hi - lo > IMAGE_MAX as u64 {
        return Err(MTOS_ERR_NO_MEM);
    }
    Ok((lo, hi))
}

fn covers(p: &Phdr, a: u64, b: u64) -> bool {
    p.p_type == PT_LOAD && p.p_vaddr < b && a < p.p_vaddr + p.p_memsz
}

impl Image {
    fn at(&self, off: usize) -> Result<*mut u8, MtStatus> {
        let f = self.frames.get(off / PAGE).copied().flatten().ok_or(MTOS_ERR_BAD_FORMAT)?;
        Ok(vm::frame_ptr(f).wrapping_add(off % PAGE))
    }

    fn write(&self, off: usize, data: &[u8]) -> Result<(), MtStatus> {
        for (i, &b) in data.iter().enumerate() {
            let p = self.at(off + i)?;
            // SAFETY: p lies in a frame of this image, reached through the
            // HHDM; nothing maps the frame yet.
            unsafe { p.write(b) };
        }
        Ok(())
    }

    fn read_u64(&self, off: usize) -> Result<u64, MtStatus> {
        let mut b = [0u8; 8];
        for (i, x) in b.iter_mut().enumerate() {
            let p = self.at(off + i)?;
            // SAFETY: as write.
            *x = unsafe { p.read() };
        }
        Ok(u64::from_le_bytes(b))
    }

    /// Builds elf (from bytes) in the slot at slot, which has room for its
    /// span and a guard page either side.
    pub fn build(elf: &Elf64, bytes: &[u8], slot: usize) -> Result<Image, MtStatus> {
        let (lo, hi) = span(elf)?;
        let n = ((hi - lo) / PAGE as u64) as usize;
        let start = slot + PAGE;
        let mut img = Image { base: start.wrapping_sub(lo as usize), start, frames: Vec::with_capacity(n) };
        if let Err(e) = img.fill(elf, bytes, lo, n) {
            img.free();
            return Err(e);
        }
        cpu().flush_icache_range(VirtAddr(start), n * PAGE);
        Ok(img)
    }

    fn fill(&mut self, elf: &Elf64, bytes: &[u8], lo: u64, n: usize) -> Result<(), MtStatus> {
        for i in 0..n {
            let a = lo + (i * PAGE) as u64;
            let used = elf.segments().any(|p| covers(&p, a, a + PAGE as u64));
            self.frames.push(if used { Some(vm::alloc_frame()?) } else { None });
        }
        for p in elf.segments().filter(|p| p.p_type == PT_LOAD) {
            let data = &bytes[p.p_offset as usize..(p.p_offset + p.p_filesz) as usize];
            self.write((p.p_vaddr - lo) as usize, data)?;
        }
        self.relocate(elf, lo)?;
        self.map(elf, lo)
    }

    // RELATIVE only (-z defs, 9C), and only into writable segments.
    fn relocate(&self, elf: &Elf64, lo: u64) -> Result<(), MtStatus> {
        let mut rela = None;
        let mut size = 0;
        let mut ent = RELA_LEN;
        for (t, v) in elf.dynamic() {
            match t {
                DT_RELA => rela = Some(v),
                DT_RELASZ => size = v,
                DT_RELAENT => ent = v,
                _ => {}
            }
        }
        let Some(rela) = rela else {
            return Ok(());
        };
        if ent != RELA_LEN || size % RELA_LEN != 0 {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        for i in 0..size / RELA_LEN {
            let e = rela.checked_add(i * RELA_LEN).and_then(|e| e.checked_sub(lo)).ok_or(MTOS_ERR_BAD_FORMAT)? as usize;
            let (off, info, addend) = (self.read_u64(e)?, self.read_u64(e + 8)?, self.read_u64(e + 16)?);
            if info as u32 != R_RELATIVE {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            let end = off.checked_add(8).ok_or(MTOS_ERR_BAD_FORMAT)?;
            let writable = |p: &Phdr| p.p_type == PT_LOAD && p.p_flags & PF_W != 0 && off >= p.p_vaddr && end <= p.p_vaddr + p.p_memsz;
            if !elf.segments().any(|p| writable(&p)) {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            let v = (self.base as u64).wrapping_add(addend);
            self.write((off - lo) as usize, &v.to_le_bytes())?;
        }
        Ok(())
    }

    fn map(&mut self, elf: &Elf64, lo: u64) -> Result<(), MtStatus> {
        for i in 0..self.frames.len() {
            let Some(pa) = self.frames[i] else {
                continue;
            };
            let a = lo + (i * PAGE) as u64;
            let p = elf.segments().find(|p| covers(p, a, a + PAGE as u64)).ok_or(MTOS_ERR_BAD_FORMAT)?;
            let prot = Prot { write: p.p_flags & PF_W != 0, exec: p.p_flags & PF_X != 0, user: false, device: false };
            // SAFETY: the page lies in this image's slot, which the
            // registry gave to it alone, and pa is its frame.
            unsafe { vm::map_sys(VirtAddr(self.start + i * PAGE), pa, prot)? };
        }
        Ok(())
    }

    /// Unmaps the image, as far as it was mapped, and frees its frames.
    /// Nothing may run in it.
    pub fn free(self) {
        for (i, f) in self.frames.into_iter().enumerate() {
            let Some(f) = f else {
                continue;
            };
            // SAFETY: the driver's code no longer runs (Driver::state); an
            // unmapped page is left alone.
            unsafe { vm::unmap_sys(VirtAddr(self.start + i * PAGE)) };
            vm::free_frame(f);
        }
    }
}
