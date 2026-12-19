// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Phdr-only ELF64 validation (mtdos-design.md §7.3). Section headers are
//! never read, so stripped and unstripped images load the same.

use base_abi::{DOS_ERR_BAD_FORMAT, DosStatus, MT_KIND_DLL, MT_KIND_EXE, MT_KIND_KRNL, MT_KIND_SYS, MT_NOTE_NAME};

pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;

pub const PT_LOAD: u32 = 1;
pub const PT_DYNAMIC: u32 = 2;
pub const PT_INTERP: u32 = 3;
pub const PT_NOTE: u32 = 4;
pub const PT_TLS: u32 = 7;
pub const PT_GNU_STACK: u32 = 0x6474_e551;
pub const PT_GNU_RELRO: u32 = 0x6474_e552;

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

pub const DT_NULL: u64 = 0;
pub const DT_NEEDED: u64 = 1;
pub const DT_PLTRELSZ: u64 = 2;
pub const DT_HASH: u64 = 4;
pub const DT_STRTAB: u64 = 5;
pub const DT_SYMTAB: u64 = 6;
pub const DT_RELA: u64 = 7;
pub const DT_RELASZ: u64 = 8;
pub const DT_RELAENT: u64 = 9;
pub const DT_STRSZ: u64 = 10;
pub const DT_SYMENT: u64 = 11;
pub const DT_SONAME: u64 = 14;
pub const DT_REL: u64 = 17;
pub const DT_PLTREL: u64 = 20;
pub const DT_TEXTREL: u64 = 22;
pub const DT_JMPREL: u64 = 23;
pub const DT_INIT_ARRAY: u64 = 25;
pub const DT_FINI_ARRAY: u64 = 26;
pub const DT_INIT_ARRAYSZ: u64 = 27;
pub const DT_FINI_ARRAYSZ: u64 = 28;
pub const DT_FLAGS: u64 = 30;
pub const DT_RELR: u64 = 36;
pub const DT_GNU_HASH: u64 = 0x6fff_fef5;
pub const DF_TEXTREL: u64 = 4;

const EHDR_LEN: usize = 64;
const PHDR_LEN: usize = 56;
const PAGE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Phdr {
    pub p_type: u32,
    pub p_flags: u32,
    pub p_offset: u64,
    pub p_vaddr: u64,
    pub p_filesz: u64,
    pub p_memsz: u64,
    pub p_align: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note<'a> {
    Exe { abi_version: u32, flags: u32 },
    Dll { abi_version: u32, flags: u32 },
    Sys { kdrv_abi_version: u32, entry_offset: u64, flags: u32, name: &'a str },
    Krnl { boot_abi_version: u32, flags: u32 },
}

#[derive(Debug, Clone, Copy)]
pub struct Elf64<'a> {
    bytes: &'a [u8],
    phoff: usize,
    phnum: usize,
    phentsize: usize,
    pub machine: u16,
    pub entry: u64,
    pub note: Note<'a>,
}

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off.checked_add(8)?)?;
    let mut a = [0; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

fn file_range(bytes: &[u8], off: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(off).ok()?;
    let end = start.checked_add(usize::try_from(len).ok()?)?;
    bytes.get(start..end)
}

fn align4(n: usize) -> Option<usize> {
    Some(n.checked_add(3)? & !3)
}

impl<'a> Elf64<'a> {
    pub fn segments(&self) -> impl Iterator<Item = Phdr> + '_ {
        (0..self.phnum).map(|i| self.phdr(i))
    }

    // Bounds were checked by parse.
    fn phdr(&self, i: usize) -> Phdr {
        let b = &self.bytes[self.phoff + i * self.phentsize..];
        Phdr {
            p_type: u32_at(b, 0).unwrap_or(0),
            p_flags: u32_at(b, 4).unwrap_or(0),
            p_offset: u64_at(b, 8).unwrap_or(0),
            p_vaddr: u64_at(b, 16).unwrap_or(0),
            p_filesz: u64_at(b, 32).unwrap_or(0),
            p_memsz: u64_at(b, 40).unwrap_or(0),
            p_align: u64_at(b, 48).unwrap_or(0),
        }
    }

    /// (tag, value) pairs of the dynamic section, up to DT_NULL.
    pub fn dynamic(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let d = self
            .segments()
            .find(|p| p.p_type == PT_DYNAMIC)
            .and_then(|p| file_range(self.bytes, p.p_offset, p.p_filesz))
            .unwrap_or(&[]);
        d.chunks_exact(16)
            .map(|e| (u64_at(e, 0).unwrap_or(DT_NULL), u64_at(e, 8).unwrap_or(0)))
            .take_while(|&(t, _)| t != DT_NULL)
    }

    fn in_load(&self, va: u64, len: u64, flags: u32) -> bool {
        let Some(end) = va.checked_add(len) else {
            return false;
        };
        self.segments().any(|p| {
            p.p_type == PT_LOAD
                && p.p_flags & flags == flags
                && va >= p.p_vaddr
                && end <= p.p_vaddr + p.p_memsz
                && (len > 0 || va < p.p_vaddr + p.p_memsz)
        })
    }
}

/// Validates bytes as an MT-DOS image for machine and returns its view if
/// it carries an MT-DOS note of exactly kind.
pub fn parse(bytes: &[u8], machine: u16, kind: u32) -> Result<Elf64<'_>, DosStatus> {
    let bad = DOS_ERR_BAD_FORMAT;
    // 1, 2: identity.
    if bytes.len() < EHDR_LEN || bytes[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(bad);
    }
    if bytes[4] != 2 || bytes[5] != 1 || bytes[6] != 1 || u16_at(bytes, 16) != Some(3) {
        return Err(bad);
    }
    // 3: machine.
    if u16_at(bytes, 18) != Some(machine) {
        return Err(bad);
    }
    // 4: phdr table.
    let entry = u64_at(bytes, 24).ok_or(bad)?;
    let phoff = usize::try_from(u64_at(bytes, 32).ok_or(bad)?).map_err(|_| bad)?;
    let phentsize = u16_at(bytes, 54).ok_or(bad)? as usize;
    let phnum = u16_at(bytes, 56).ok_or(bad)? as usize;
    if phentsize < PHDR_LEN {
        return Err(bad);
    }
    let end = phnum.checked_mul(phentsize).and_then(|n| n.checked_add(phoff)).ok_or(bad)?;
    if end > bytes.len() {
        return Err(bad);
    }
    let mut elf = Elf64 {
        bytes,
        phoff,
        phnum,
        phentsize,
        machine,
        entry,
        note: Note::Exe { abi_version: 0, flags: 0 },
    };

    // 5: loads first, so later checks can rely on their bounds.
    for (i, p) in elf.segments().enumerate() {
        if p.p_type == PT_LOAD {
            check_load(&elf, i, &p)?;
        }
    }
    // 6, 7, 8.
    for p in elf.segments() {
        match p.p_type {
            PT_GNU_STACK if p.p_flags & PF_X != 0 => return Err(bad),
            PT_DYNAMIC => {
                let dynamic = file_range(bytes, p.p_offset, p.p_filesz).ok_or(bad)?;
                if !elf.in_load(p.p_vaddr, p.p_memsz, PF_R) {
                    return Err(bad);
                }
                check_dynamic(dynamic)?;
            }
            PT_NOTE => {
                file_range(bytes, p.p_offset, p.p_filesz).ok_or(bad)?;
            }
            _ => {}
        }
    }

    // 9: entry point.
    if (kind == MT_KIND_EXE || kind == MT_KIND_KRNL) && !elf.in_load(entry, 0, PF_R | PF_X) {
        return Err(bad);
    }

    // 10: the MT-DOS note.
    let note = elf
        .segments()
        .filter(|p| p.p_type == PT_NOTE)
        .find_map(|p| find_note(file_range(bytes, p.p_offset, p.p_filesz)?, kind).transpose())
        .ok_or(bad)??;
    if let Note::Sys { entry_offset, .. } = note {
        if !elf.in_load(entry_offset, 0, PF_R | PF_X) {
            return Err(bad);
        }
    }
    elf.note = note;
    Ok(elf)
}

// 5: one PT_LOAD against the file and every earlier PT_LOAD.
fn check_load(elf: &Elf64, i: usize, p: &Phdr) -> Result<(), DosStatus> {
    let bad = DOS_ERR_BAD_FORMAT;
    if p.p_filesz > p.p_memsz || file_range(elf.bytes, p.p_offset, p.p_filesz).is_none() {
        return Err(bad);
    }
    let end = p.p_vaddr.checked_add(p.p_memsz).ok_or(bad)?;
    if p.p_vaddr % PAGE != p.p_offset % PAGE {
        return Err(bad);
    }
    if p.p_flags & (PF_W | PF_X) == PF_W | PF_X {
        return Err(bad);
    }
    let first = p.p_vaddr / PAGE;
    let last = end.div_ceil(PAGE);
    for q in elf.segments().take(i).filter(|q| q.p_type == PT_LOAD) {
        let qend = q.p_vaddr + q.p_memsz;
        if p.p_vaddr < qend && q.p_vaddr < end {
            return Err(bad);
        }
        let shares = first < qend.div_ceil(PAGE) && q.p_vaddr / PAGE < last;
        if shares && q.p_flags != p.p_flags {
            return Err(bad);
        }
    }
    Ok(())
}

// 8: DT_RELA only.
fn check_dynamic(d: &[u8]) -> Result<(), DosStatus> {
    for e in d.chunks_exact(16) {
        let tag = u64_at(e, 0).unwrap_or(DT_NULL);
        let val = u64_at(e, 8).unwrap_or(0);
        match tag {
            DT_NULL => return Ok(()),
            DT_REL | DT_RELR | DT_TEXTREL => return Err(DOS_ERR_BAD_FORMAT),
            DT_FLAGS if val & DF_TEXTREL != 0 => return Err(DOS_ERR_BAD_FORMAT),
            _ => {}
        }
    }
    Ok(())
}

fn find_note(seg: &[u8], kind: u32) -> Result<Option<Note<'_>>, DosStatus> {
    let bad = DOS_ERR_BAD_FORMAT;
    let mut off = 0;
    while off < seg.len() {
        let namesz = u32_at(seg, off).ok_or(bad)? as usize;
        let descsz = u32_at(seg, off + 4).ok_or(bad)? as usize;
        let n_type = u32_at(seg, off + 8).ok_or(bad)?;
        let name_off = off + 12;
        let desc_off = name_off.checked_add(align4(namesz).ok_or(bad)?).ok_or(bad)?;
        let desc_end = desc_off.checked_add(descsz).ok_or(bad)?;
        let name = seg.get(name_off..name_off.checked_add(namesz).ok_or(bad)?).ok_or(bad)?;
        let desc = seg.get(desc_off..desc_end).ok_or(bad)?;
        if namesz == MT_NOTE_NAME.len() && name == MT_NOTE_NAME && n_type == kind {
            return decode_note(desc, kind).map(Some);
        }
        off = align4(desc_end).ok_or(bad)?;
    }
    Ok(None)
}

fn decode_note(d: &[u8], kind: u32) -> Result<Note<'_>, DosStatus> {
    let bad = DOS_ERR_BAD_FORMAT;
    let w0 = u32_at(d, 0).ok_or(bad)?;
    match kind {
        MT_KIND_EXE => Ok(Note::Exe { abi_version: w0, flags: u32_at(d, 4).ok_or(bad)? }),
        MT_KIND_DLL => Ok(Note::Dll { abi_version: w0, flags: u32_at(d, 4).ok_or(bad)? }),
        MT_KIND_KRNL => Ok(Note::Krnl { boot_abi_version: w0, flags: u32_at(d, 4).ok_or(bad)? }),
        MT_KIND_SYS => {
            let n = u16_at(d, 16).ok_or(bad)? as usize;
            let name = d.get(18..18 + n).ok_or(bad)?;
            let name = core::str::from_utf8(name).map_err(|_| bad)?;
            if name.is_empty() || name.contains('\0') {
                return Err(bad);
            }
            Ok(Note::Sys {
                kdrv_abi_version: w0,
                entry_offset: u64_at(d, 4).ok_or(bad)?,
                flags: u32_at(d, 12).ok_or(bad)?,
                name,
            })
        }
        _ => Err(bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base_abi::DOS_ERR_BAD_FORMAT as BAD;

    const TEXT: u64 = 0x1000;
    const DATA: u64 = 0x2000;
    const NOTE: u64 = 0x3000;
    const DYN: u64 = 0x3100;
    const SIZE: usize = 0x3200;

    struct Img {
        b: [u8; SIZE],
        ph: usize,
    }

    impl Img {
        fn put16(&mut self, o: usize, v: u16) {
            self.b[o..o + 2].copy_from_slice(&v.to_le_bytes());
        }
        fn put32(&mut self, o: usize, v: u32) {
            self.b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn put64(&mut self, o: usize, v: u64) {
            self.b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        }

        fn phdr(&mut self, t: u32, f: u32, off: u64, va: u64, filesz: u64, memsz: u64) {
            let o = 64 + self.ph * 56;
            self.put32(o, t);
            self.put32(o + 4, f);
            self.put64(o + 8, off);
            self.put64(o + 16, va);
            self.put64(o + 24, va);
            self.put64(o + 32, filesz);
            self.put64(o + 40, memsz);
            self.put64(o + 48, 4096);
            self.ph += 1;
            self.put16(56, self.ph as u16);
        }

        fn note(&mut self, kind: u32, desc: &[u8]) {
            let o = NOTE as usize;
            self.put32(o, 7);
            self.put32(o + 4, desc.len() as u32);
            self.put32(o + 8, kind);
            self.b[o + 12..o + 19].copy_from_slice(b"MT-DOS\0");
            self.b[o + 20..o + 20 + desc.len()].copy_from_slice(desc);
        }

        // A minimal exe: text RX, data RW, note and dynamic in an R page.
        fn new(kind: u32) -> Img {
            let mut m = Img { b: [0; SIZE], ph: 0 };
            m.b[0..4].copy_from_slice(b"\x7fELF");
            m.b[4] = 2;
            m.b[5] = 1;
            m.b[6] = 1;
            m.put16(16, 3);
            m.put16(18, EM_X86_64);
            m.put64(24, TEXT + 0x10);
            m.put64(32, 64);
            m.put16(54, 56);
            m.phdr(PT_LOAD, PF_R | PF_X, TEXT, TEXT, 0x100, 0x100);
            m.phdr(PT_LOAD, PF_R | PF_W, DATA, DATA, 0x100, 0x200);
            m.phdr(PT_LOAD, PF_R, NOTE, NOTE, 0x200, 0x200);
            m.phdr(PT_NOTE, PF_R, NOTE, NOTE, 0x40, 0x40);
            m.phdr(PT_DYNAMIC, PF_R, DYN, DYN, 0x20, 0x20);
            m.phdr(PT_GNU_STACK, PF_R | PF_W, 0, 0, 0, 0);
            m.note(kind, &[1, 0, 0, 0, 0, 0, 0, 0]);
            m.put64(DYN as usize, DT_RELA);
            m
        }
    }

    fn sys(entry: u64, name: &[u8]) -> Img {
        let mut m = Img::new(MT_KIND_SYS);
        let mut d = [0u8; 64];
        d[0..4].copy_from_slice(&1u32.to_le_bytes());
        d[4..12].copy_from_slice(&entry.to_le_bytes());
        d[16..18].copy_from_slice(&(name.len() as u16).to_le_bytes());
        d[18..18 + name.len()].copy_from_slice(name);
        m.note(MT_KIND_SYS, &d[..18 + name.len()]);
        m
    }

    #[test]
    fn valid_exe() {
        let m = Img::new(MT_KIND_EXE);
        let e = parse(&m.b, EM_X86_64, MT_KIND_EXE).unwrap();
        assert_eq!(e.entry, TEXT + 0x10);
        assert_eq!(e.note, Note::Exe { abi_version: 1, flags: 0 });
        assert_eq!(e.segments().filter(|p| p.p_type == PT_LOAD).count(), 3);
        assert_eq!(e.dynamic().collect::<std::vec::Vec<_>>(), [(DT_RELA, 0)]);
    }

    #[test]
    fn valid_sys_unaligned_entry_offset() {
        let m = sys(TEXT + 0x20, b"sys-fat");
        let e = parse(&m.b, EM_X86_64, MT_KIND_SYS).unwrap();
        let want = Note::Sys { kdrv_abi_version: 1, entry_offset: TEXT + 0x20, flags: 0, name: "sys-fat" };
        assert_eq!(e.note, want);
    }

    #[test]
    fn rejects_identity() {
        assert_eq!(parse(&[0; 63], EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        for (off, v) in [(0, 0u8), (4, 1), (5, 2), (6, 0), (16, 2)] {
            let mut m = Img::new(MT_KIND_EXE);
            m.b[off] = v;
            assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD), "{off}");
        }
        let m = Img::new(MT_KIND_EXE);
        assert_eq!(parse(&m.b, EM_AARCH64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_phdr_table() {
        let mut m = Img::new(MT_KIND_EXE);
        m.put16(54, 55);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.put64(32, u64::MAX - 8);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.put16(56, u16::MAX);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    // Patch field at byte off of phdr i.
    fn patched(i: usize, off: usize, v: u64) -> Img {
        let mut m = Img::new(MT_KIND_EXE);
        let o = 64 + i * 56 + off;
        if off == 4 {
            m.put32(o, v as u32);
        } else {
            m.put64(o, v);
        }
        m
    }

    #[test]
    fn rejects_bad_loads() {
        let cases = [
            patched(0, 32, 0x200),         // filesz > memsz
            patched(0, 8, SIZE as u64),    // offset past file
            patched(1, 16, u64::MAX - 8),  // vaddr + memsz overflows
            patched(1, 16, DATA + 8),      // vaddr/offset incongruent
            patched(0, 4, (PF_R | PF_W | PF_X) as u64),
        ];
        for (i, m) in cases.iter().enumerate() {
            assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD), "case {i}");
        }
    }

    #[test]
    fn rejects_overlap() {
        // Same flags, overlapping range.
        let mut m = patched(1, 4, (PF_R | PF_X) as u64);
        let o = 64 + 56;
        m.put64(o + 8, TEXT + 0x80);
        m.put64(o + 16, TEXT + 0x80);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_shared_page_conflict() {
        // Data starts on the text page with different flags.
        let mut m = Img::new(MT_KIND_EXE);
        let o = 64 + 56;
        m.put64(o + 8, TEXT + 0x800);
        m.put64(o + 16, TEXT + 0x800);
        m.put64(o + 32, 0x10);
        m.put64(o + 40, 0x10);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_exec_stack() {
        let m = patched(5, 4, (PF_R | PF_W | PF_X) as u64);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_dynamic() {
        for tag in [DT_REL, DT_RELR, DT_TEXTREL] {
            let mut m = Img::new(MT_KIND_EXE);
            m.put64(DYN as usize + 16, tag);
            assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD), "{tag}");
        }
        let mut m = Img::new(MT_KIND_EXE);
        m.put64(DYN as usize, DT_FLAGS);
        m.put64(DYN as usize + 8, DF_TEXTREL);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        // Entries after DT_NULL are ignored.
        let mut m = Img::new(MT_KIND_EXE);
        m.put64(DYN as usize + 16, DT_NULL);
        m.put64(DYN as usize + 32, DT_REL);
        assert!(parse(&m.b, EM_X86_64, MT_KIND_EXE).is_ok());
        // Out of file, and outside any readable load.
        let m = patched(4, 8, SIZE as u64);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let m = patched(4, 16, 0x9000);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_entry() {
        let mut m = Img::new(MT_KIND_EXE);
        m.put64(24, DATA);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        m.put64(24, TEXT + 0x100);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        // DLLs have no entry requirement.
        let mut m = Img::new(MT_KIND_DLL);
        m.put64(24, 0);
        assert!(parse(&m.b, EM_X86_64, MT_KIND_DLL).is_ok());
    }

    #[test]
    fn rejects_notes() {
        let m = Img::new(MT_KIND_EXE);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_KRNL).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.put32(NOTE as usize, 8);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.b[NOTE as usize + 12] = b'm';
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.put32(NOTE as usize + 4, u32::MAX);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let mut m = Img::new(MT_KIND_EXE);
        m.put32(NOTE as usize + 4, 4);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
        let m = patched(3, 8, SIZE as u64);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_EXE).err(), Some(BAD));
    }

    #[test]
    fn rejects_sys_note() {
        let m = sys(DATA, b"x");
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_SYS).err(), Some(BAD));
        let m = sys(TEXT, b"");
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_SYS).err(), Some(BAD));
        let m = sys(TEXT, b"\xff");
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_SYS).err(), Some(BAD));
        let mut m = sys(TEXT, b"abc");
        m.put32(NOTE as usize + 4, 18 + 2);
        assert_eq!(parse(&m.b, EM_X86_64, MT_KIND_SYS).err(), Some(BAD));
    }
}
