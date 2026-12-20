// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! DT_RELA relocation, all bound at load (DF_BIND_NOW): RELATIVE, 64,
//! GLOB_DAT, JUMP_SLOT, and static TLS (27A).

use base_abi::MTOS_ERR_BAD_FORMAT;
use base_abi::MtStatus;
use base_rtl::elf64::{DT_NULL, DT_PLTRELSZ, DT_RELA, DT_RELASZ, PT_DYNAMIC};

use crate::registry::Registry;

#[cfg(target_arch = "x86_64")]
mod r {
    pub const NONE: u32 = 0;
    pub const ABS64: u32 = 1;
    pub const GLOB_DAT: u32 = 6;
    pub const JUMP_SLOT: u32 = 7;
    pub const RELATIVE: u32 = 8;
    pub const DTPMOD64: u32 = 16;
    pub const DTPOFF64: u32 = 17;
    pub const TPOFF64: u32 = 18;
}

#[cfg(target_arch = "aarch64")]
mod r {
    pub const NONE: u32 = 0;
    pub const ABS64: u32 = 257;
    pub const GLOB_DAT: u32 = 1025;
    pub const JUMP_SLOT: u32 = 1026;
    pub const RELATIVE: u32 = 1027;
    pub const DTPMOD64: u32 = 1028;
    pub const DTPOFF64: u32 = 1029;
    pub const TPOFF64: u32 = 1030;
}

/// # Safety
///
/// a must be mapped and readable.
unsafe fn rd(a: usize) -> u64 {
    // SAFETY: per the caller.
    unsafe { (a as *const u64).read_unaligned() }
}

/// Applies mtos.dll's own relocations, which may only be RELATIVE, before
/// any other code of it runs. Until it returns every pointer in mtos.dll's
/// data, the GOT included, is wrong, so it must not call through one:
/// its arithmetic wraps, and only the debug UB checks for null pointers,
/// which a mapped image never trips, could reach a panic. False if the
/// image has anything else to relocate.
///
/// # Safety
///
/// base is where the kernel mapped mtos.dll's vaddr 0, headers included,
/// and nothing else of mtos.dll has run.
pub unsafe fn relocate_self(base: usize) -> bool {
    // SAFETY: the kernel validated and mapped the image, and its first
    // PT_LOAD maps the headers; the same holds for every read below.
    let phoff = unsafe { rd(base.wrapping_add(32)) } as usize;
    // SAFETY: as above.
    let phnum = unsafe { (base.wrapping_add(56) as *const u16).read_unaligned() } as usize;
    let mut dynamic = 0;
    let mut k = 0;
    while k < phnum {
        let p = base.wrapping_add(phoff).wrapping_add(k.wrapping_mul(56));
        // SAFETY: as above.
        if unsafe { (p as *const u32).read_unaligned() } == PT_DYNAMIC {
            // SAFETY: as above.
            dynamic = base.wrapping_add(unsafe { rd(p.wrapping_add(16)) } as usize);
        }
        k = k.wrapping_add(1);
    }
    if dynamic == 0 {
        return false;
    }
    let (mut rela, mut relasz) = (0, 0);
    loop {
        // SAFETY: as above.
        let (tag, val) = unsafe { (rd(dynamic), rd(dynamic.wrapping_add(8))) };
        match tag {
            DT_NULL => break,
            DT_RELA => rela = base.wrapping_add(val as usize),
            DT_RELASZ => relasz = val as usize,
            DT_PLTRELSZ if val != 0 => return false,
            _ => {}
        }
        dynamic = dynamic.wrapping_add(16);
    }
    let mut off = 0;
    while off < relasz {
        let e = rela.wrapping_add(off);
        // SAFETY: as above.
        let (at, info, addend) = unsafe { (rd(e), rd(e.wrapping_add(8)), rd(e.wrapping_add(16))) };
        if info as u32 != r::RELATIVE {
            return false;
        }
        // SAFETY: a RELATIVE target is in mtos.dll's writable data, which
        // the kernel gave this process its own copy of.
        unsafe { (base.wrapping_add(at as usize) as *mut u64).write_unaligned((base as u64).wrapping_add(addend)) };
        off = off.wrapping_add(24);
    }
    true
}

/// Applies every relocation of module i. Run again on mtos.dll it is a
/// no-op: RELATIVE is all it has.
pub fn relocate(reg: &Registry, i: usize) -> Result<(), MtStatus> {
    let bad = MTOS_ERR_BAD_FORMAT;
    let img = &reg.module(i).ok_or(bad)?.img;
    for e in img.relas() {
        let (off, info, addend) = e.ok_or(bad)?;
        let typ = info as u32;
        if typ == r::NONE {
            continue;
        }
        let at = img.bias.checked_add(off as usize).ok_or(bad)?;
        if !img.writable(at, 8) {
            return Err(bad);
        }
        let sym = (info >> 32) as u32;
        let v = match typ {
            r::RELATIVE => (img.bias as u64).wrapping_add_signed(addend),
            r::ABS64 | r::GLOB_DAT | r::JUMP_SLOT => match reg.resolve(i, sym)? {
                Some((j, s)) => {
                    let m = reg.module(j).ok_or(bad)?;
                    (m.img.bias as u64).wrapping_add(s.value).wrapping_add_signed(addend)
                }
                None => 0,
            },
            r::DTPMOD64 => reg.resolve(i, sym)?.map_or(0, |(j, _)| j as u64 + 1),
            r::DTPOFF64 => reg.resolve(i, sym)?.map_or(0, |(_, s)| s.value).wrapping_add_signed(addend),
            r::TPOFF64 => {
                let (j, s) = reg.resolve(i, sym)?.ok_or(bad)?;
                let m = reg.module(j).ok_or(bad)?;
                if m.img.tls.is_none() {
                    return Err(bad);
                }
                s.value.wrapping_add_signed(addend).wrapping_add_signed(m.tls_off as i64)
            }
            _ => return Err(bad),
        };
        // SAFETY: inside a writable PT_LOAD of the image (checked above);
        // only the thread holding the registry lock relocates.
        unsafe { (at as *mut u64).write_unaligned(v) };
    }
    Ok(())
}
