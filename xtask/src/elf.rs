// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! check-elf: the amd64 images `build` leaves in target/, against
//! mtos-design.md §7. base_rtl::elf64 does what the loaders do (W^X,
//! segments sharing no page, non-exec PT_GNU_STACK, DT_RELA only, the
//! exact MtOS note); this adds each kind's linking rules.

use std::fs;
use std::path::Path;

use base_abi::{MT_KIND_DLL, MT_KIND_EXE, MT_KIND_KRNL, MT_KIND_SYS};
use base_rtl::elf64::{self, DT_INIT_ARRAY, DT_NEEDED, DT_STRTAB, EM_X86_64, Elf64, PT_GNU_STACK, PT_LOAD, PT_TLS};

use crate::image::{PROGRAMS, SYS_DRIVERS};

const SHT_DYNSYM: u32 = 11;

pub fn check(root: &Path) -> Vec<String> {
    let t = root.join("target/amd64-unknown-mtos/debug");
    let d = root.join("drv/target/amd64-unknown-mtos/debug");
    let mut imgs = vec![(t.join("mtoskrnl"), MT_KIND_KRNL), (root.join("target/mtos-amd64/mtos.dll"), MT_KIND_DLL)];
    for s in SYS_DRIVERS {
        imgs.push((d.join(format!("lib{}.so", s.replace('-', "_"))), MT_KIND_SYS));
    }
    for (_, bin) in PROGRAMS {
        imgs.push((t.join(bin), MT_KIND_EXE));
    }
    imgs.iter().filter_map(|(p, k)| check_one(p, *k).err().map(|e| format!("{}: {e}", p.display()))).collect()
}

fn check_one(path: &Path, kind: u32) -> Result<(), String> {
    let b = fs::read(path).map_err(|e| e.to_string())?;
    let elf = elf64::parse(&b, EM_X86_64, kind).map_err(|e| format!("not a valid image: error {e}"))?;
    if !elf.segments().any(|p| p.p_type == PT_GNU_STACK) {
        return Err(String::from("no PT_GNU_STACK"));
    }
    // An exe's static TLS is set up by mtos.dll; nothing sets up one for
    // the kernel, a driver or mtos.dll itself.
    if kind != MT_KIND_EXE && elf.segments().any(|p| p.p_type == PT_TLS && p.p_memsz != 0) {
        return Err(String::from("PT_TLS"));
    }
    let mut needed = Vec::new();
    for (_, v) in elf.dynamic().filter(|&(t, _)| t == DT_NEEDED) {
        needed.push(dynstr(&b, &elf, v).ok_or("bad DT_NEEDED")?);
    }
    let want: &[&str] = if kind == MT_KIND_EXE { &["mtos.dll"] } else { &[] };
    if needed != want {
        return Err(format!("DT_NEEDED {needed:?}, want {want:?}"));
    }
    if kind != MT_KIND_KRNL && kind != MT_KIND_SYS {
        return Ok(());
    }
    if elf.dynamic().any(|(t, _)| t == DT_INIT_ARRAY) {
        return Err(String::from("DT_INIT_ARRAY"));
    }
    let n = undefs(&b).ok_or("bad section headers")?;
    if n != 0 {
        return Err(format!("{n} undefined symbols"));
    }
    Ok(())
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

// The string at off in the dynamic string table.
fn dynstr<'a>(b: &'a [u8], elf: &Elf64, off: u64) -> Option<&'a str> {
    let (_, va) = elf.dynamic().find(|&(t, _)| t == DT_STRTAB)?;
    let p = elf.segments().find(|p| p.p_type == PT_LOAD && va >= p.p_vaddr && va < p.p_vaddr + p.p_filesz)?;
    let start = usize::try_from(p.p_offset + (va - p.p_vaddr) + off).ok()?;
    let s = b.get(start..)?;
    std::str::from_utf8(&s[..s.iter().position(|&c| c == 0)?]).ok()
}

// Undefined dynamic symbols, from the section headers: the loaders never
// read them, but the images built here keep them.
fn undefs(b: &[u8]) -> Option<usize> {
    let shoff = usize::try_from(u64_at(b, 40)?).ok()?;
    let shentsize = u16_at(b, 58)? as usize;
    let shnum = u16_at(b, 60)? as usize;
    let mut n = 0;
    for i in 0..shnum {
        let sh = shoff + i * shentsize;
        if u32_at(b, sh + 4)? != SHT_DYNSYM {
            continue;
        }
        let off = usize::try_from(u64_at(b, sh + 24)?).ok()?;
        let size = usize::try_from(u64_at(b, sh + 32)?).ok()?;
        let ent = usize::try_from(u64_at(b, sh + 56)?).ok()?;
        if ent == 0 {
            return None;
        }
        // Symbol 0 is the null symbol; st_shndx 0 is SHN_UNDEF.
        for s in (off + ent..off + size).step_by(ent) {
            if u16_at(b, s + 6)? == 0 {
                n += 1;
            }
        }
    }
    Some(n)
}
