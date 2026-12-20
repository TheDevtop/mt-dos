// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mapped images: phdrs, PT_DYNAMIC and dynamic symbols read in place,
//! every access bounded by the image's PT_LOADs. The headers are mapped
//! with the first PT_LOAD (tgt/exe.ld, tgt/dll.ld), so an image is found
//! from its bias alone. map_dll maps a \lib\ DLL the same way the kernel
//! maps an exe (13A), after base_rtl::elf64 has validated the file.

use base_abi::{
    MTOS_API_VERSION, MTOS_ERR_ABI_MISMATCH, MTOS_ERR_BAD_FORMAT, MTOS_ERR_INVALID_ARG, MTOS_INVALID_FID, MTOS_PROT_EXEC,
    MTOS_PROT_READ, MTOS_PROT_WRITE, MtStatus, MT_KIND_DLL,
};
use base_rtl::elf64::{self, Elf64, Note, PF_R, PF_W, PF_X, PT_DYNAMIC, PT_GNU_RELRO, PT_LOAD, PT_TLS};
use base_rtl::elf64::{
    DT_FINI_ARRAY, DT_FINI_ARRAYSZ, DT_GNU_HASH, DT_HASH, DT_INIT_ARRAY, DT_INIT_ARRAYSZ, DT_JMPREL, DT_NEEDED,
    DT_NULL, DT_PLTREL, DT_PLTRELSZ, DT_RELA, DT_RELAENT, DT_RELASZ, DT_SONAME, DT_STRSZ, DT_STRTAB, DT_SYMENT,
    DT_SYMTAB,
};
use mtdll_rt::PAGE;
use mtdll_sys as sys;

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = elf64::EM_X86_64;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = elf64::EM_AARCH64;

pub const LOADS: usize = 8;
pub const NEEDED: usize = 16;
pub const NAME_MAX: usize = 255;

const EHDR: usize = 64;
const PHDR: usize = 56;
const SYM: usize = 24;
const RELA: usize = 24;
const OREAD: u8 = 0;

const STB_LOCAL: u8 = 0;
const STB_WEAK: u8 = 2;
pub const STT_TLS: u8 = 6;

#[derive(Clone, Copy)]
struct Load {
    lo: usize,
    hi: usize,
    flags: u32,
}

#[derive(Clone, Copy)]
pub struct Tls {
    pub template: usize,
    pub filesz: usize,
    pub memsz: usize,
    pub align: usize,
}

#[derive(Clone, Copy)]
pub struct Sym {
    pub name: u32,
    pub info: u8,
    pub other: u8,
    pub shndx: u16,
    pub value: u64,
}

impl Sym {
    pub const NONE: Sym = Sym { name: 0, info: 0, other: 0, shndx: 0, value: 0 };

    fn bind(&self) -> u8 {
        self.info >> 4
    }

    pub fn is_tls(&self) -> bool {
        self.info & 0xf == STT_TLS
    }

    pub fn is_weak(&self) -> bool {
        self.bind() == STB_WEAK
    }

    /// Bound to its own module: never looked up by name.
    pub fn is_local(&self) -> bool {
        self.shndx != 0 && (self.bind() == STB_LOCAL || self.other & 3 != 0)
    }

    // Defined, global or weak, and of default or protected visibility.
    fn is_exported(&self) -> bool {
        self.shndx != 0 && self.bind() != STB_LOCAL && matches!(self.other & 3, 0 | 3)
    }
}

/// One relocation: (offset, info, addend).
pub type Rela = (u64, u64, i64);

/// A mapped image. All addresses are absolute.
#[derive(Clone, Copy)]
pub struct Image {
    /// Where vaddr 0 is mapped.
    pub bias: usize,
    loads: [Load; LOADS],
    nloads: usize,
    pub entry: usize,
    pub tls: Option<Tls>,
    /// The PT_GNU_RELRO pages, [lo, hi).
    pub relro: (usize, usize),
    symtab: usize,
    strtab: usize,
    strsz: usize,
    hash: usize,
    gnu_hash: usize,
    rela: (usize, usize),
    jmprel: (usize, usize),
    /// (address, count) of DT_INIT_ARRAY and DT_FINI_ARRAY.
    pub init: (usize, usize),
    pub fini: (usize, usize),
    soname: Option<u32>,
    needed: [u32; NEEDED],
    nneeded: usize,
}

fn u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_le(b: &[u8], off: usize) -> u64 {
    let mut a = [0; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

fn page_down(v: usize) -> usize {
    v & !(PAGE - 1)
}

impl Image {
    /// Reads the image whose vaddr 0 is mapped at bias.
    ///
    /// # Safety
    ///
    /// bias must be the base of a mapped MtOS image whose first PT_LOAD
    /// holds its ELF header and phdrs, mapped for as long as the Image is
    /// used.
    pub unsafe fn read(bias: usize) -> Result<Image, MtStatus> {
        let bad = MTOS_ERR_BAD_FORMAT;
        // SAFETY: the header is mapped at bias, per the caller.
        let eh = unsafe { core::slice::from_raw_parts(bias as *const u8, EHDR) };
        let phoff = usize::try_from(u64_le(eh, 32)).map_err(|_| bad)?;
        let phnum = u16_le(eh, 56) as usize;
        if u16_le(eh, 54) as usize != PHDR {
            return Err(bad);
        }
        let at = bias.checked_add(phoff).ok_or(bad)?;
        // SAFETY: the phdrs are mapped with the header, per the caller.
        let ph = unsafe { core::slice::from_raw_parts(at as *const u8, phnum * PHDR) };
        let mut img = Image {
            bias,
            loads: [Load { lo: 0, hi: 0, flags: 0 }; LOADS],
            nloads: 0,
            entry: bias.checked_add(u64_le(eh, 24) as usize).ok_or(bad)?,
            tls: None,
            relro: (0, 0),
            symtab: 0,
            strtab: 0,
            strsz: 0,
            hash: 0,
            gnu_hash: 0,
            rela: (0, 0),
            jmprel: (0, 0),
            init: (0, 0),
            fini: (0, 0),
            soname: None,
            needed: [0; NEEDED],
            nneeded: 0,
        };
        let mut dynamic = (0, 0);
        for p in ph.chunks_exact(PHDR) {
            let flags = u32_le(p, 4);
            let lo = bias.checked_add(u64_le(p, 16) as usize).ok_or(bad)?;
            let memsz = u64_le(p, 40) as usize;
            let hi = lo.checked_add(memsz).ok_or(bad)?;
            match u32_le(p, 0) {
                PT_LOAD => {
                    if img.nloads == LOADS {
                        return Err(bad);
                    }
                    img.loads[img.nloads] = Load { lo, hi, flags };
                    img.nloads += 1;
                }
                PT_DYNAMIC => dynamic = (lo, memsz),
                PT_TLS if memsz > 0 => {
                    let filesz = u64_le(p, 32) as usize;
                    let align = u64_le(p, 48) as usize;
                    img.tls = Some(Tls { template: lo, filesz, memsz, align });
                }
                PT_GNU_RELRO => img.relro = (page_down(lo), page_down(hi)),
                _ => {}
            }
        }
        img.read_dynamic(dynamic.0, dynamic.1)?;
        if let Some(t) = img.tls {
            img.get(t.template, t.filesz).ok_or(bad)?;
        }
        Ok(img)
    }

    fn read_dynamic(&mut self, at: usize, len: usize) -> Result<(), MtStatus> {
        let bad = MTOS_ERR_BAD_FORMAT;
        // The loads do not change: read through a copy while filling self.
        let img = *self;
        let d = img.get(at, len).ok_or(bad)?;
        let bias = self.bias;
        let addr = |v: u64| bias.checked_add(v as usize).ok_or(bad);
        let (mut initsz, mut finisz) = (0, 0);
        for e in d.chunks_exact(16) {
            let (tag, val) = (u64_le(e, 0), u64_le(e, 8));
            match tag {
                DT_NULL => break,
                DT_NEEDED => {
                    if self.nneeded == NEEDED {
                        return Err(bad);
                    }
                    self.needed[self.nneeded] = val as u32;
                    self.nneeded += 1;
                }
                DT_SONAME => self.soname = Some(val as u32),
                DT_SYMTAB => self.symtab = addr(val)?,
                DT_STRTAB => self.strtab = addr(val)?,
                DT_STRSZ => self.strsz = val as usize,
                DT_HASH => self.hash = addr(val)?,
                DT_GNU_HASH => self.gnu_hash = addr(val)?,
                DT_RELA => self.rela.0 = addr(val)?,
                DT_RELASZ => self.rela.1 = val as usize / RELA,
                DT_JMPREL => self.jmprel.0 = addr(val)?,
                DT_PLTRELSZ => self.jmprel.1 = val as usize / RELA,
                DT_INIT_ARRAY => self.init.0 = addr(val)?,
                DT_INIT_ARRAYSZ => initsz = val as usize,
                DT_FINI_ARRAY => self.fini.0 = addr(val)?,
                DT_FINI_ARRAYSZ => finisz = val as usize,
                DT_RELAENT if val as usize != RELA => return Err(bad),
                DT_SYMENT if val as usize != SYM => return Err(bad),
                DT_PLTREL if val != DT_RELA => return Err(bad),
                _ => {}
            }
        }
        self.init.1 = initsz / 8;
        self.fini.1 = finisz / 8;
        for (a, n, size) in [(self.rela.0, self.rela.1, RELA), (self.jmprel.0, self.jmprel.1, RELA), (self.init.0, self.init.1, 8), (self.fini.0, self.fini.1, 8)] {
            let len = n.checked_mul(size).ok_or(bad)?;
            if len > 0 {
                self.get(a, len).ok_or(bad)?;
            }
        }
        Ok(())
    }

    /// len bytes at va, if a PT_LOAD of the image covers all of them.
    fn get(&self, va: usize, len: usize) -> Option<&[u8]> {
        let end = va.checked_add(len)?;
        self.loads[..self.nloads].iter().find(|l| va >= l.lo && end <= l.hi)?;
        // SAFETY: the PT_LOAD is mapped while the image is (Image::read).
        Some(unsafe { core::slice::from_raw_parts(va as *const u8, len) })
    }

    /// Whether a relocation may write len bytes at va: W^X keeps code out.
    pub fn writable(&self, va: usize, len: usize) -> bool {
        let Some(end) = va.checked_add(len) else {
            return false;
        };
        self.loads[..self.nloads].iter().any(|l| va >= l.lo && end <= l.hi && l.flags & PF_W != 0)
    }

    fn u32_at(&self, va: usize) -> Option<u32> {
        self.get(va, 4).map(|b| u32_le(b, 0))
    }

    /// The NUL-terminated string at offset off of the string table.
    fn str(&self, off: u32) -> Option<&[u8]> {
        let off = off as usize;
        let s = self.get(self.strtab.checked_add(off)?, self.strsz.checked_sub(off)?)?;
        let n = s.iter().position(|&c| c == 0)?;
        Some(&s[..n])
    }

    pub fn soname(&self) -> Option<&[u8]> {
        self.str(self.soname?)
    }

    pub fn needed(&self) -> impl Iterator<Item = Option<&[u8]>> + '_ {
        self.needed[..self.nneeded].iter().map(|&n| self.str(n))
    }

    pub fn sym(&self, i: u32) -> Option<Sym> {
        let b = self.get(self.symtab.checked_add((i as usize).checked_mul(SYM)?)?, SYM)?;
        Some(Sym { name: u32_le(b, 0), info: b[4], other: b[5], shndx: u16_le(b, 6), value: u64_le(b, 8) })
    }

    pub fn sym_name(&self, s: &Sym) -> Option<&[u8]> {
        self.str(s.name)
    }

    /// DT_RELA then DT_JMPREL; None for one out of bounds.
    pub fn relas(&self) -> impl Iterator<Item = Option<Rela>> + '_ {
        let rela = (0..self.rela.1).map(|k| self.rela.0 + k * RELA);
        let jmprel = (0..self.jmprel.1).map(|k| self.jmprel.0 + k * RELA);
        rela.chain(jmprel).map(|a| self.get(a, RELA).map(|b| (u64_le(b, 0), u64_le(b, 8), u64_le(b, 16) as i64)))
    }

    fn exported(&self, i: u32, name: &[u8]) -> Option<Sym> {
        let s = self.sym(i)?;
        (s.is_exported() && self.str(s.name)? == name).then_some(s)
    }

    /// The symbol name defines and exports, by DT_HASH or DT_GNU_HASH.
    pub fn lookup(&self, name: &[u8]) -> Option<Sym> {
        if self.hash != 0 {
            let nbucket = self.u32_at(self.hash)? as usize;
            let nchain = self.u32_at(self.hash + 4)?;
            if nbucket == 0 {
                return None;
            }
            let chain = self.hash + 8 + nbucket * 4;
            let mut i = self.u32_at(self.hash + 8 + elf_hash(name) as usize % nbucket * 4)?;
            for _ in 0..nchain {
                if i == 0 {
                    return None;
                }
                if let Some(s) = self.exported(i, name) {
                    return Some(s);
                }
                i = self.u32_at(chain + i as usize * 4)?;
            }
            return None;
        }
        if self.gnu_hash != 0 {
            let g = self.gnu_hash;
            let nbucket = self.u32_at(g)? as usize;
            let symoff = self.u32_at(g + 4)?;
            let bloom = self.u32_at(g + 8)? as usize;
            if nbucket == 0 {
                return None;
            }
            let buckets = g + 16 + bloom * 8;
            let chain = buckets + nbucket * 4;
            let h = gnu_hash(name);
            let mut i = self.u32_at(buckets + h as usize % nbucket * 4)?;
            if i < symoff {
                return None;
            }
            loop {
                let c = self.u32_at(chain + (i - symoff) as usize * 4)?;
                if c | 1 == h | 1 {
                    if let Some(s) = self.exported(i, name) {
                        return Some(s);
                    }
                }
                if c & 1 != 0 {
                    return None;
                }
                i += 1;
            }
        }
        None
    }
}

fn elf_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &c in name {
        h = (h << 4).wrapping_add(c as u32);
        let g = h & 0xf000_0000;
        h ^= g >> 24;
        h &= !g;
    }
    h
}

fn gnu_hash(name: &[u8]) -> u32 {
    name.iter().fold(5381u32, |h, &c| h.wrapping_mul(33).wrapping_add(c as u32))
}

fn prot_of(flags: u32) -> u32 {
    let mut p = 0;
    if flags & PF_R != 0 {
        p |= MTOS_PROT_READ;
    }
    if flags & PF_W != 0 {
        p |= MTOS_PROT_WRITE;
    }
    if flags & PF_X != 0 {
        p |= MTOS_PROT_EXEC;
    }
    p
}

/// \lib\name mapped (13A): its Image and the (base, length) span to
/// unmap it by.
pub fn map_dll(name: &[u8]) -> Result<(Image, (usize, usize)), MtStatus> {
    if name.len() > NAME_MAX {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let mut path = [0u8; 5 + NAME_MAX];
    path[..5].copy_from_slice(b"\\lib\\");
    path[5..5 + name.len()].copy_from_slice(name);
    let (fid, _) = sys::walk(&path[..5 + name.len()], 0)?;
    let r = sys::open(fid, OREAD).and_then(|_| sys::create_section(0, MTOS_PROT_READ | MTOS_PROT_WRITE, fid)).and_then(|sec| {
        let r = map_section(sec);
        let _ = sys::close_handle(sec);
        r
    });
    let _ = sys::clunk(fid);
    r
}

/// # Safety
///
/// va..va+len must be mapped readable and stay so while the slice is used.
unsafe fn view<'a>(va: usize, len: usize) -> &'a [u8] {
    // SAFETY: per the caller.
    unsafe { core::slice::from_raw_parts(va as *const u8, len) }
}

fn map_section(sec: u64) -> Result<(Image, (usize, usize)), MtStatus> {
    let hdr = sys::map_view(sec, 0, PAGE, MTOS_PROT_READ, 0)?;
    // SAFETY: hdr is a fresh read-only view of a page.
    let end = file_end(unsafe { view(hdr, PAGE) });
    // SAFETY: nothing uses the view past here.
    let _ = unsafe { sys::unmap_view(hdr, PAGE) };
    let end = end?;
    let len = end.checked_next_multiple_of(PAGE).ok_or(MTOS_ERR_BAD_FORMAT)?;
    let file = sys::map_view(sec, 0, len, MTOS_PROT_READ, 0)?;
    // SAFETY: file is a fresh read-only view of len >= end bytes.
    let r = place(sec, unsafe { view(file, end) });
    // SAFETY: nothing uses the view past here.
    let _ = unsafe { sys::unmap_view(file, len) };
    r
}

/// The bytes of the file the phdrs in its first page cover.
fn file_end(hdr: &[u8]) -> Result<usize, MtStatus> {
    let bad = MTOS_ERR_BAD_FORMAT;
    let phoff = usize::try_from(u64_le(hdr, 32)).map_err(|_| bad)?;
    let phnum = u16_le(hdr, 56) as usize;
    let table = phoff.checked_add(phnum * PHDR).ok_or(bad)?;
    if u16_le(hdr, 54) as usize != PHDR || table > hdr.len() {
        return Err(bad);
    }
    let mut end = table;
    for p in hdr[phoff..table].chunks_exact(PHDR) {
        let e = u64_le(p, 8).checked_add(u64_le(p, 32)).ok_or(bad)?;
        end = end.max(usize::try_from(e).map_err(|_| bad)?);
    }
    Ok(end)
}

/// Validates the DLL file bytes and maps its PT_LOADs from sec into a
/// fresh reservation.
fn place(sec: u64, bytes: &[u8]) -> Result<(Image, (usize, usize)), MtStatus> {
    let bad = MTOS_ERR_BAD_FORMAT;
    let elf = elf64::parse(bytes, MACHINE, MT_KIND_DLL)?;
    if let Note::Dll { abi_version, .. } = elf.note {
        if abi_version != MTOS_API_VERSION {
            return Err(MTOS_ERR_ABI_MISMATCH);
        }
    }
    // parse bounded the phdr table by the file.
    let table = u64_le(bytes, 32) as usize + u16_le(bytes, 56) as usize * PHDR;
    let headers = elf.segments().any(|p| p.p_type == PT_LOAD && p.p_offset == 0 && p.p_vaddr == 0 && p.p_filesz as usize >= table);
    if !headers {
        return Err(bad);
    }
    let mut max = 0u64;
    for p in elf.segments().filter(|p| p.p_type == PT_LOAD) {
        if p.p_memsz > p.p_filesz && p.p_flags & PF_W == 0 {
            return Err(bad);
        }
        max = max.max((p.p_vaddr + p.p_memsz).next_multiple_of(PAGE as u64));
    }
    let span = usize::try_from(max).map_err(|_| bad)?;
    let base = sys::reserve_range(span, PAGE)?;
    let r = map_segs(sec, &elf, base).and_then(|_| {
        // SAFETY: the image was just mapped at base, headers first.
        unsafe { Image::read(base) }
    });
    if r.is_err() {
        // SAFETY: nothing uses the half-mapped image.
        let _ = unsafe { sys::unmap_view(base, span) };
    }
    r.map(|img| (img, (base, span)))
}

fn map_segs(sec: u64, elf: &Elf64, base: usize) -> Result<(), MtStatus> {
    let p = PAGE as u64;
    for s in elf.segments().filter(|s| s.p_type == PT_LOAD) {
        let prot = prot_of(s.p_flags);
        let va0 = base + (s.p_vaddr / p * p) as usize;
        let mut file_end = va0;
        if s.p_filesz > 0 {
            let off0 = s.p_offset / p * p;
            let len = (s.p_offset + s.p_filesz - off0).next_multiple_of(p) as usize;
            sys::map_view(sec, off0, len, prot, va0)?;
            file_end = va0 + len;
            let bss = base + (s.p_vaddr + s.p_filesz) as usize;
            if s.p_memsz > s.p_filesz && bss < file_end {
                // SAFETY: the tail of a writable view just mapped.
                unsafe { core::ptr::write_bytes(bss as *mut u8, 0, file_end - bss) };
            }
        }
        let mem_end = base + (s.p_vaddr + s.p_memsz).next_multiple_of(p) as usize;
        if mem_end > file_end {
            let z = sys::create_section((mem_end - file_end) as u64, MTOS_PROT_READ | MTOS_PROT_WRITE, MTOS_INVALID_FID)?;
            let r = sys::map_view(z, 0, mem_end - file_end, prot, file_end);
            let _ = sys::close_handle(z);
            r?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        assert_eq!(elf_hash(b""), 0);
        assert_eq!(elf_hash(b"printf"), 0x077905a6);
        assert_eq!(gnu_hash(b""), 5381);
        assert_eq!(gnu_hash(b"printf"), 0x156b2bb8);
    }
}
