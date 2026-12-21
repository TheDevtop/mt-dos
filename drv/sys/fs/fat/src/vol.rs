// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The volume: \srv\blk0\data as a client, the partition holding the FAT32
//! file system, its FAT and cluster chains.

use alloc::vec;
use alloc::vec::Vec;

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT, MTOS_ERR_IO, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus,
};
use base_proto::{MAX_MSIZE, MAXWELEM, Msg, OREAD, ORDWR, decode};
use sdk_kdrv::Host;

pub const SECTOR: usize = 512;
// Bytes per request to blk0, well inside its msize.
const IO_MAX: usize = 32 * 1024;
const MASK: u32 = 0x0FFF_FFFF;
const EOC: u32 = 0x0FFF_FFF8;
const END: u32 = 0x0FFF_FFFF;
// The fids sys-fat uses as blk0's client.
const ROOT_FID: u32 = 1;
const DATA_FID: u32 = 2;
const BSIZE_FID: u32 = 3;

pub fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn le64(b: &[u8], o: usize) -> u64 {
    le32(b, o) as u64 | (le32(b, o + 4) as u64) << 32
}

fn byte_off(lba: u64) -> Result<u64, MtStatus> {
    lba.checked_mul(SECTOR as u64).ok_or(MTOS_ERR_IO)
}

// The disk's bsize must be SECTOR: FAT here is 512-byte sectors only.
fn sector_size(host: Host, chan: u64) -> Result<(), MtStatus> {
    let mut w = [""; MAXWELEM];
    w[0] = "bsize";
    host.call(chan, &Msg::Twalk { fid: ROOT_FID, new_fid: BSIZE_FID, nwname: 1, wname: w })?;
    let r = host
        .call(chan, &Msg::Topen { fid: BSIZE_FID, mode: OREAD })
        .and_then(|_| host.call(chan, &Msg::Tread { fid: BSIZE_FID, offset: 0, count: 16 }));
    let _ = host.call(chan, &Msg::Tclunk { fid: BSIZE_FID });
    match decode(&r?, MAX_MSIZE)? {
        (_, Msg::Rread { data }) if data == b"512\n" => Ok(()),
        _ => Err(MTOS_ERR_UNSUPPORTED),
    }
}

struct Disk {
    host: Host,
    chan: u64,
    ro: bool,
}

impl Disk {
    fn open(host: Host, chan: u64) -> Result<Disk, MtStatus> {
        host.call(chan, &Msg::Tattach { fid: ROOT_FID, args: b"" })?;
        let r = sector_size(host, chan).and_then(|_| {
            let mut w = [""; MAXWELEM];
            w[0] = "data";
            host.call(chan, &Msg::Twalk { fid: ROOT_FID, new_fid: DATA_FID, nwname: 1, wname: w })
        });
        let _ = host.call(chan, &Msg::Tclunk { fid: ROOT_FID });
        r?;
        let d = Disk { host, chan, ro: false };
        match host.call(chan, &Msg::Topen { fid: DATA_FID, mode: ORDWR }) {
            Ok(_) => Ok(d),
            Err(MTOS_ERR_ACCESS) => {
                host.call(chan, &Msg::Topen { fid: DATA_FID, mode: OREAD })?;
                Ok(Disk { ro: true, ..d })
            }
            Err(e) => Err(e),
        }
    }

    // Whole sectors from lba into buf.
    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), MtStatus> {
        let base = byte_off(lba)?;
        for (i, c) in buf.chunks_mut(IO_MAX).enumerate() {
            let m = Msg::Tread { fid: DATA_FID, offset: base + (i * IO_MAX) as u64, count: c.len() as u32 };
            let rep = self.host.call(self.chan, &m)?;
            match decode(&rep, MAX_MSIZE)? {
                (_, Msg::Rread { data }) if data.len() == c.len() => c.copy_from_slice(data),
                _ => return Err(MTOS_ERR_IO),
            }
        }
        Ok(())
    }

    fn write(&self, lba: u64, buf: &[u8]) -> Result<(), MtStatus> {
        if self.ro {
            return Err(MTOS_ERR_ACCESS);
        }
        let base = byte_off(lba)?;
        for (i, c) in buf.chunks(IO_MAX).enumerate() {
            let m = Msg::Twrite { fid: DATA_FID, offset: base + (i * IO_MAX) as u64, data: c };
            let rep = self.host.call(self.chan, &m)?;
            match decode(&rep, MAX_MSIZE)? {
                (_, Msg::Rwrite { count }) if count as usize == c.len() => {}
                _ => return Err(MTOS_ERR_IO),
            }
        }
        Ok(())
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = self.host.call(self.chan, &Msg::Tclunk { fid: DATA_FID });
    }
}

// What the FAT32 boot sector says, if it is one.
struct Bpb {
    spc: u64,
    reserved: u64,
    nfats: u64,
    fat_len: u64,
    total: u64,
    root: u32,
    fsinfo: u64,
}

fn bpb(b: &[u8]) -> Option<Bpb> {
    let spc = b[13];
    let total = match le16(b, 19) {
        0 => le32(b, 32) as u64,
        n => n as u64,
    };
    let ok = b[510..512] == [0x55, 0xAA]
        && le16(b, 11) as usize == SECTOR
        && spc.is_power_of_two()
        && le16(b, 14) != 0
        && b[16] != 0
        // No fixed root directory, no 16-bit FAT size: FAT32.
        && le16(b, 17) == 0
        && le16(b, 22) == 0
        && le32(b, 36) != 0;
    ok.then(|| Bpb {
        spc: spc as u64,
        reserved: le16(b, 14) as u64,
        nfats: b[16] as u64,
        fat_len: le32(b, 36) as u64,
        total,
        root: le32(b, 44),
        fsinfo: le16(b, 48) as u64,
    })
}

// The first sectors of the disk's partitions, GPT or MBR, in table order.
fn partitions(d: &Disk) -> Result<Vec<u64>, MtStatus> {
    let mut s = [0u8; SECTOR];
    d.read(1, &mut s)?;
    let mut v = Vec::new();
    if &s[..8] == b"EFI PART" {
        let (lba, n, size) = (le64(&s, 72), le32(&s, 80).min(128) as usize, le32(&s, 84) as usize);
        if !(128..=SECTOR).contains(&size) || SECTOR % size != 0 {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        let mut t = vec![0u8; (n * size).div_ceil(SECTOR) * SECTOR];
        d.read(lba, &mut t)?;
        for e in t.chunks(size).take(n) {
            if e[..16].iter().any(|&b| b != 0) {
                v.push(le64(e, 32));
            }
        }
        return Ok(v);
    }
    d.read(0, &mut s)?;
    if s[510..512] == [0x55, 0xAA] {
        for e in s[446..510].chunks(16) {
            if e[4] != 0 {
                v.push(le32(e, 8) as u64);
            }
        }
    }
    Ok(v)
}

pub struct Vol {
    disk: Disk,
    spc: u64,
    fat: u64,
    fat_len: u64,
    nfats: u64,
    data: u64,
    nclusters: u32,
    pub root: u32,
    fsinfo: Option<u64>,
    // FSInfo's free count has been marked unknown.
    fsinfo_stale: bool,
    // The FAT sector last used.
    cache: Option<(u64, [u8; SECTOR])>,
    hint: u32,
}

impl Vol {
    /// Opens chan's data and the FAT32 file system on partition part
    /// (1-based), or on the first that holds one.
    pub fn mount(host: Host, chan: u64, part: Option<usize>) -> Result<Vol, MtStatus> {
        let disk = Disk::open(host, chan)?;
        let mut parts = partitions(&disk)?;
        if parts.is_empty() {
            // A disk with no table may be one file system.
            parts.push(0);
        }
        let mut s = [0u8; SECTOR];
        let mut found = None;
        for (i, &base) in parts.iter().enumerate() {
            if part.is_some_and(|p| p != i + 1) {
                continue;
            }
            disk.read(base, &mut s)?;
            if let Some(b) = bpb(&s) {
                found = Some((base, b));
                break;
            }
        }
        let (base, b) = found.ok_or(MTOS_ERR_NOT_FOUND)?;
        let bad = MTOS_ERR_BAD_FORMAT;
        let fat = base.checked_add(b.reserved).ok_or(bad)?;
        let data = b.fat_len.checked_mul(b.nfats).and_then(|n| fat.checked_add(n)).ok_or(bad)?;
        let end = base.checked_add(b.total).ok_or(bad)?;
        let n = end.checked_sub(data).ok_or(bad)? / b.spc;
        // No more clusters than the FAT has entries for.
        let nclusters = n.min(b.fat_len * (SECTOR as u64 / 4) - 2).min(MASK as u64 - 16) as u32;
        if b.root < 2 || b.root >= nclusters + 2 {
            return Err(bad);
        }
        let fsinfo = (b.fsinfo != 0 && b.fsinfo < b.reserved).then_some(base + b.fsinfo);
        Ok(Vol {
            disk,
            spc: b.spc,
            fat,
            fat_len: b.fat_len,
            nfats: b.nfats,
            data,
            nclusters,
            root: b.root,
            fsinfo,
            fsinfo_stale: false,
            cache: None,
            hint: 2,
        })
    }

    pub fn ro(&self) -> bool {
        self.disk.ro
    }

    pub fn csize(&self) -> usize {
        self.spc as usize * SECTOR
    }

    fn lba(&self, c: u32) -> u64 {
        self.data + (c as u64 - 2) * self.spc
    }

    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.nclusters + 2
    }

    // The FAT sector holding cluster c's entry, and the entry's offset.
    fn fat_at(&mut self, c: u32) -> Result<(u64, usize), MtStatus> {
        if !self.valid(c) {
            return Err(MTOS_ERR_IO);
        }
        let off = c as u64 * 4;
        let lba = self.fat + off / SECTOR as u64;
        if self.cache.is_none_or(|(l, _)| l != lba) {
            let mut s = [0u8; SECTOR];
            self.disk.read(lba, &mut s)?;
            self.cache = Some((lba, s));
        }
        Ok((lba, (off % SECTOR as u64) as usize))
    }

    fn get(&mut self, c: u32) -> Result<u32, MtStatus> {
        let (_, i) = self.fat_at(c)?;
        let s = &self.cache.as_ref().ok_or(MTOS_ERR_IO)?.1;
        Ok(le32(s, i) & MASK)
    }

    // Sets cluster c's entry in every FAT copy, keeping the top bits.
    fn set(&mut self, c: u32, v: u32) -> Result<(), MtStatus> {
        let (lba, i) = self.fat_at(c)?;
        let s = &mut self.cache.as_mut().ok_or(MTOS_ERR_IO)?.1;
        let old = le32(s, i);
        s[i..i + 4].copy_from_slice(&(old & !MASK | v & MASK).to_le_bytes());
        let copy = *s;
        for k in 0..self.nfats {
            self.disk.write(lba + k * self.fat_len, &copy)?;
        }
        self.stale_fsinfo()
    }

    // Free counts are not kept: FSInfo says unknown once anything moves.
    fn stale_fsinfo(&mut self) -> Result<(), MtStatus> {
        let Some(lba) = self.fsinfo.filter(|_| !self.fsinfo_stale) else {
            return Ok(());
        };
        self.fsinfo_stale = true;
        let mut s = [0u8; SECTOR];
        self.disk.read(lba, &mut s)?;
        if le32(&s, 0) != 0x4161_5252 || le32(&s, 484) != 0x6141_7272 {
            return Ok(());
        }
        s[488..496].fill(0xFF);
        self.disk.write(lba, &s)
    }

    /// The cluster after c, None at the end of its chain.
    pub fn next(&mut self, c: u32) -> Result<Option<u32>, MtStatus> {
        match self.get(c)? {
            v if v >= EOC => Ok(None),
            v if self.valid(v) => Ok(Some(v)),
            _ => Err(MTOS_ERR_IO),
        }
    }

    /// A free cluster, made the end of a chain and linked after prev.
    pub fn alloc(&mut self, prev: Option<u32>) -> Result<u32, MtStatus> {
        let n = self.nclusters;
        for k in 0..n {
            let c = 2 + (self.hint - 2 + k) % n;
            if self.get(c)? == 0 {
                self.set(c, END)?;
                if let Some(p) = prev {
                    self.set(p, c)?;
                }
                self.hint = c;
                return Ok(c);
            }
        }
        Err(MTOS_ERR_NO_MEM)
    }

    pub fn free_chain(&mut self, first: u32) -> Result<(), MtStatus> {
        let mut c = Some(first).filter(|&c| c != 0);
        for _ in 0..self.nclusters {
            let Some(x) = c else {
                return Ok(());
            };
            c = self.next(x)?;
            self.set(x, 0)?;
        }
        Err(MTOS_ERR_IO)
    }

    // Where bytes [off, off+len) of the chain from first lie: runs of
    // adjacent clusters as (sector, byte offset from it, length). Short
    // if the chain ends first.
    fn segs(&mut self, first: u32, off: u64, len: usize) -> Result<Vec<(u64, u64, usize)>, MtStatus> {
        let cs = self.csize() as u64;
        let mut v = Vec::new();
        let mut c = first;
        for _ in 0..off / cs {
            match self.next(c)? {
                Some(n) => c = n,
                None => return Ok(v),
            }
        }
        let (mut pos, mut left) = (off % cs, len as u64);
        while left > 0 {
            let (start, mut last, mut n) = (c, c, 1u64);
            let mut after = self.next(last)?;
            while n * cs - pos < left && n * cs < IO_MAX as u64 && after == Some(last + 1) {
                last += 1;
                n += 1;
                after = self.next(last)?;
            }
            let k = (n * cs - pos).min(left);
            v.push((self.lba(start), pos, k as usize));
            left -= k;
            match after {
                Some(a) if left > 0 => (c, pos) = (a, 0),
                _ => break,
            }
            if v.len() > self.nclusters as usize {
                return Err(MTOS_ERR_IO);
            }
        }
        Ok(v)
    }

    fn read_span(&self, lba: u64, pos: u64, out: &mut [u8]) -> Result<(), MtStatus> {
        let lba = lba + pos / SECTOR as u64;
        let skip = (pos % SECTOR as u64) as usize;
        if skip == 0 && out.len() % SECTOR == 0 {
            return self.disk.read(lba, out);
        }
        let mut t = vec![0u8; (skip + out.len()).div_ceil(SECTOR) * SECTOR];
        self.disk.read(lba, &mut t)?;
        out.copy_from_slice(&t[skip..skip + out.len()]);
        Ok(())
    }

    fn write_span(&self, lba: u64, pos: u64, data: &[u8]) -> Result<(), MtStatus> {
        let lba = lba + pos / SECTOR as u64;
        let skip = (pos % SECTOR as u64) as usize;
        if skip == 0 && data.len() % SECTOR == 0 {
            return self.disk.write(lba, data);
        }
        let mut t = vec![0u8; (skip + data.len()).div_ceil(SECTOR) * SECTOR];
        self.disk.read(lba, &mut t)?;
        t[skip..skip + data.len()].copy_from_slice(data);
        self.disk.write(lba, &t)
    }

    /// Bytes of the chain from first at off; fewer if the chain ends.
    pub fn read_at(&mut self, first: u32, off: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if first == 0 {
            return Ok(0);
        }
        let mut done = 0;
        for (lba, pos, k) in self.segs(first, off, out.len())? {
            self.read_span(lba, pos, &mut out[done..done + k])?;
            done += k;
        }
        Ok(done)
    }

    /// Writes data at off, growing the chain from *first (0: none yet).
    pub fn write_at(&mut self, first: &mut u32, off: u64, data: &[u8]) -> Result<(), MtStatus> {
        let need = (off + data.len() as u64).div_ceil(self.csize() as u64);
        if need == 0 {
            return Ok(());
        }
        if *first == 0 {
            *first = self.alloc(None)?;
        }
        let mut c = *first;
        for _ in 1..need {
            c = match self.next(c)? {
                Some(n) => n,
                None => self.alloc(Some(c))?,
            };
        }
        let mut done = 0;
        for (lba, pos, k) in self.segs(*first, off, data.len())? {
            self.write_span(lba, pos, &data[done..done + k])?;
            done += k;
        }
        Ok(())
    }

    /// Zeroes cluster c.
    pub fn zero(&mut self, c: u32) -> Result<(), MtStatus> {
        let z = vec![0u8; self.csize()];
        self.disk.write(self.lba(c), &z)
    }

    /// The directory whose chain starts at c, whole, with each sector's
    /// address.
    pub fn dir(&mut self, c: u32) -> Result<(Vec<u8>, Vec<u64>), MtStatus> {
        let (mut raw, mut lbas) = (Vec::new(), Vec::new());
        let mut c = Some(c);
        // FAT directories hold at most 65536 entries.
        while let Some(x) = c {
            if raw.len() >= 65536 * 32 {
                return Err(MTOS_ERR_IO);
            }
            let at = raw.len();
            raw.resize(at + self.csize(), 0);
            self.disk.read(self.lba(x), &mut raw[at..])?;
            lbas.extend((0..self.spc).map(|k| self.lba(x) + k));
            c = self.next(x)?;
        }
        Ok((raw, lbas))
    }

    /// The last cluster of the chain from c.
    pub fn last(&mut self, mut c: u32) -> Result<u32, MtStatus> {
        for _ in 0..self.nclusters {
            match self.next(c)? {
                Some(n) => c = n,
                None => return Ok(c),
            }
        }
        Err(MTOS_ERR_IO)
    }

    pub fn sector(&self, lba: u64) -> Result<[u8; SECTOR], MtStatus> {
        let mut s = [0u8; SECTOR];
        self.disk.read(lba, &mut s)?;
        Ok(s)
    }

    pub fn put_sector(&self, lba: u64, s: &[u8; SECTOR]) -> Result<(), MtStatus> {
        self.disk.write(lba, s)
    }

    pub fn cluster_lba(&self, c: u32) -> u64 {
        self.lba(c)
    }
}
