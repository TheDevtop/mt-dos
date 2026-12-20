// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validates mtoskrnl.exe and lays it out in one physical span, relocated
//! for KERNEL_VIRT_BASE.

use base_abi::MT_KIND_KRNL;
use base_bootabi::{BOOT_ABI_VERSION, KERNEL_VIRT_BASE};
use base_rtl::elf64::{
    self, DT_INIT_ARRAY, DT_NEEDED, DT_RELA, DT_RELAENT, DT_RELASZ, Note, PF_W, PF_X, PT_INTERP, PT_LOAD, PT_TLS,
};

use crate::arch;
use crate::handoff::Attr;
use crate::{Fail, Mem, Pages};

pub const MAX_SEGS: usize = 16;

#[derive(Clone, Copy)]
pub struct Seg {
    pub vaddr: u64,
    pub memsz: u64,
    pub attr: Attr,
}

pub struct Kernel {
    pub image: Pages,
    pub entry: u64,
    pub segs: [Seg; MAX_SEGS],
    pub nsegs: usize,
}

const BAD: u64 = base_abi::MTOS_ERR_BAD_FORMAT as u64;

pub fn load(mem: &Mem, file: &[u8]) -> Result<Kernel, Fail> {
    let elf = elf64::parse(file, arch::MACHINE, MT_KIND_KRNL).map_err(|e| ("not an MT_KIND_KRNL image", e as u64))?;
    match elf.note {
        Note::Krnl { boot_abi_version, .. } if boot_abi_version == BOOT_ABI_VERSION => {}
        _ => return Err(("boot ABI version mismatch", BAD)),
    }
    if elf.segments().any(|p| p.p_type == PT_TLS || p.p_type == PT_INTERP) {
        return Err(("PT_TLS or PT_INTERP in kernel", BAD));
    }
    let (mut rela, mut relasz, mut relaent) = (0, 0, 24);
    for (tag, val) in elf.dynamic() {
        match tag {
            DT_NEEDED | DT_INIT_ARRAY => return Err(("DT_NEEDED or DT_INIT_ARRAY in kernel", BAD)),
            DT_RELA => rela = val,
            DT_RELASZ => relasz = val,
            DT_RELAENT => relaent = val,
            _ => {}
        }
    }
    if relaent != 24 || relasz % 24 != 0 {
        return Err(("bad DT_RELAENT or DT_RELASZ", relaent));
    }

    let mut k = Kernel { image: Pages { phys: 0, len: 0 }, entry: elf.entry, segs: [Seg { vaddr: 0, memsz: 0, attr: Attr::Data }; MAX_SEGS], nsegs: 0 };
    let mut span = 0u64;
    for p in elf.segments().filter(|p| p.p_type == PT_LOAD) {
        if k.nsegs == MAX_SEGS {
            return Err(("too many PT_LOAD segments", BAD));
        }
        let attr = if p.p_flags & PF_X != 0 {
            Attr::Code
        } else if p.p_flags & PF_W != 0 {
            Attr::Data
        } else {
            Attr::RoData
        };
        k.segs[k.nsegs] = Seg { vaddr: p.p_vaddr, memsz: p.p_memsz, attr };
        k.nsegs += 1;
        // parse checked p_vaddr + p_memsz.
        span = span.max(p.p_vaddr + p.p_memsz);
    }
    if span == 0 || span > 1 << 30 {
        return Err(("kernel span empty or over 1 GiB", span));
    }

    let mut image = mem.alloc(span)?;
    let img = image.slice_mut();
    for p in elf.segments().filter(|p| p.p_type == PT_LOAD) {
        let (off, va, n) = (p.p_offset as usize, p.p_vaddr as usize, p.p_filesz as usize);
        img[va..va + n].copy_from_slice(&file[off..off + n]);
    }

    let end = rela.checked_add(relasz).ok_or(("bad DT_RELA", BAD))?;
    if end > span {
        return Err(("DT_RELA outside image", rela));
    }
    let mut r = rela as usize;
    while (r as u64) < end {
        let e = &img[r..r + 24];
        let off = u64::from_le_bytes(e[0..8].try_into().unwrap_or([0; 8]));
        let info = u64::from_le_bytes(e[8..16].try_into().unwrap_or([0; 8]));
        let addend = u64::from_le_bytes(e[16..24].try_into().unwrap_or([0; 8]));
        if info as u32 != arch::R_RELATIVE {
            return Err(("relocation other than RELATIVE", info));
        }
        let at = off.checked_add(8).filter(|&x| x <= span).ok_or(("relocation outside image", off))?;
        img[(at - 8) as usize..at as usize].copy_from_slice(&KERNEL_VIRT_BASE.wrapping_add(addend).to_le_bytes());
        r += 24;
    }
    k.image = image;
    Ok(k)
}
