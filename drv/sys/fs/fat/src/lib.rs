// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-fat.sys: a FAT32 file system on \srv\blk0, published as \srv\fat0.
//! cfg: blk=<srv name>;srv=<name>;part=auto|<n>. The volume is found at the first
//! attach: a driver's own requests get no replies until its entry returns.
//! Names match without regard to ASCII case; new names keep theirs in a
//! long name. No rename yet: wstat is unsupported.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod dir;
mod vol;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_BUSY, MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_DIR,
    MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus,
};
use base_proto::{
    OAPPEND, OREAD, OTRUNC, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_HIDDEN, STAT_READ, STAT_SYSTEM,
    STAT_WRITE, Server, Stat, WalkResult, dir_read,
};
use sdk_kdrv::{Driver, Host, export_kdrv};

use dir::{
    ATTR_ARCHIVE, ATTR_DIR, ATTR_HIDDEN, ATTR_RO, ATTR_SYSTEM, Ent, FREE, Loc, alias, check_name, entries, fat_time,
    fields, parse, sfn_of, short_entry, unix_ns,
};
use vol::{SECTOR, Vol};

// Bytes of zeros written at a time to fill a gap past the end.
const ZEROS: usize = 32 * 1024;

struct Node {
    // Its long-name entries and 8.3 entry; none for the root.
    slots: Vec<Loc>,
    name: String,
    mode: Option<u8>,
}

// What a file's 8.3 entry says now.
struct Info {
    dir: bool,
    first: u32,
    size: u32,
    attr: u8,
    time: u16,
    date: u16,
}

impl Info {
    fn of(e: &Ent) -> Info {
        Info { dir: e.attr & ATTR_DIR != 0, first: e.first, size: e.size, attr: e.attr, time: e.time, date: e.date }
    }
}

// An entry's place on disk names its file; the root is 0.
fn qid(slots: &[Loc], dir: bool) -> Qid {
    let path = slots.last().map_or(0, |l| l.lba << 4 | (l.off / 32) as u64);
    Qid { kind: if dir { QID_DIR } else { QID_FILE }, version: 0, path }
}

struct Fat {
    host: Host,
    blk: u64,
    part: Option<usize>,
    vol: Option<Vol>,
    fids: BTreeMap<u32, Node>,
}

impl Fat {
    fn vol(&mut self) -> Result<&mut Vol, MtStatus> {
        self.vol.as_mut().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn node(&self, fid: u32) -> Result<&Node, MtStatus> {
        self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn info(&mut self, slots: &[Loc]) -> Result<Info, MtStatus> {
        let v = self.vol()?;
        let Some(l) = slots.last() else {
            return Ok(Info { dir: true, first: v.root, size: 0, attr: ATTR_DIR, time: 0, date: 0 });
        };
        let s = v.sector(l.lba)?;
        let e = &s[l.off..l.off + 32];
        // Removed through another fid.
        if e[0] == 0 || e[0] == FREE {
            return Err(MTOS_ERR_NOT_FOUND);
        }
        let (first, size, time, date) = fields(e);
        Ok(Info { dir: e[11] & ATTR_DIR != 0, first, size, attr: e[11], time, date })
    }

    fn mode(&self, attr: u8) -> u32 {
        let ro = attr & ATTR_RO != 0 || self.vol.as_ref().is_some_and(|v| v.ro());
        let mut m = STAT_READ;
        if !ro {
            m |= STAT_WRITE;
        }
        if attr & ATTR_HIDDEN != 0 {
            m |= STAT_HIDDEN;
        }
        if attr & ATTR_SYSTEM != 0 {
            m |= STAT_SYSTEM;
        }
        m
    }

    fn stat_of(&self, slots: &[Loc], name: &str, i: &Info) -> Stat {
        let size = if i.dir { 0 } else { i.size as u64 };
        let mut s = Stat::new(qid(slots, i.dir), self.mode(i.attr), size, unix_ns(i.time, i.date));
        let _ = s.set_name(name);
        s
    }

    fn list(&mut self, dir: u32) -> Result<Vec<Ent>, MtStatus> {
        let (raw, lbas) = self.vol()?.dir(dir)?;
        Ok(parse(&raw, &lbas))
    }

    fn now(&self) -> (u16, u16) {
        fat_time(self.host.time().1)
    }

    fn put(&mut self, l: Loc, e: &[u8; 32]) -> Result<(), MtStatus> {
        let v = self.vol()?;
        let mut s = v.sector(l.lba)?;
        s[l.off..l.off + 32].copy_from_slice(e);
        v.put_sector(l.lba, &s)
    }

    // Rewrites the 8.3 entry at l with first and size, stamped now.
    fn update(&mut self, l: Loc, first: u32, size: u32) -> Result<(), MtStatus> {
        let (t, d) = self.now();
        let v = self.vol()?;
        let mut s = v.sector(l.lba)?;
        let e = &mut s[l.off..l.off + 32];
        e[11] |= ATTR_ARCHIVE;
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[22..24].copy_from_slice(&t.to_le_bytes());
        e[24..26].copy_from_slice(&d.to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        v.put_sector(l.lba, &s)
    }

    // Puts ents in consecutive free slots of directory dir, growing it by
    // a cluster if it has none; returns where they went.
    fn add(&mut self, dir: u32, ents: &[[u8; 32]]) -> Result<Vec<Loc>, MtStatus> {
        for _ in 0..2 {
            let (raw, lbas) = self.vol()?.dir(dir)?;
            let mut run = 0;
            for i in 0..raw.len() / 32 {
                if raw[i * 32] != 0 && raw[i * 32] != FREE {
                    run = 0;
                    continue;
                }
                run += 1;
                if run == ents.len() {
                    let at = |k: usize| Loc { lba: lbas[k * 32 / SECTOR], off: k * 32 % SECTOR };
                    let locs: Vec<Loc> = (i + 1 - run..=i).map(at).collect();
                    for (l, e) in locs.iter().zip(ents) {
                        self.put(*l, e)?;
                    }
                    return Ok(locs);
                }
            }
            let v = self.vol()?;
            let last = v.last(dir)?;
            let c = v.alloc(Some(last))?;
            v.zero(c)?;
        }
        Err(MTOS_ERR_NO_MEM)
    }
}

impl Driver for Fat {
    const NAME: &'static str = "sys-fat";

    fn init(host: Host, cfg: &[u8]) -> Result<Fat, MtStatus> {
        let cfg = core::str::from_utf8(cfg).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let (mut blk, mut srv, mut part) = ("blk0", "fat0", None);
        for kv in cfg.split(';').filter(|s| !s.is_empty()) {
            match kv.split_once('=') {
                Some(("blk", v)) => blk = v,
                Some(("srv", v)) => srv = v,
                Some(("part", "auto")) => part = None,
                Some(("part", v)) => part = Some(v.parse::<usize>().ok().filter(|&n| n > 0).ok_or(MTOS_ERR_INVALID_ARG)?),
                _ => return Err(MTOS_ERR_INVALID_ARG),
            }
        }
        let blk = host.open(blk)?;
        host.publish(srv)?;
        Ok(Fat { host, blk, part, vol: None, fids: BTreeMap::new() })
    }
}

impl Server for Fat {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }

    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        if self.vol.is_none() {
            self.vol = Some(Vol::mount(self.host, self.blk, self.part)?);
        }
        self.fids.insert(fid, Node { slots: Vec::new(), name: String::new(), mode: None });
        Ok(qid(&[], true))
    }

    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }

    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let n = self.node(fid)?;
        let (mut slots, mut name) = (n.slots.clone(), n.name.clone());
        let mut w = WalkResult::default();
        for wn in wnames {
            let i = self.info(&slots)?;
            if !i.dir {
                break;
            }
            let Some(e) = self.list(i.first)?.into_iter().find(|e| e.name.eq_ignore_ascii_case(wn)) else {
                break;
            };
            w.wqid[w.nwqid as usize] = qid(&e.slots, e.attr & ATTR_DIR != 0);
            w.nwqid += 1;
            (slots, name) = (e.slots, e.name);
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, Node { slots, name, mode: None });
        }
        Ok(w)
    }

    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let slots = self.node(fid)?.slots.clone();
        let i = self.info(&slots)?;
        let write = mode & 3 != OREAD;
        if write && i.dir {
            return Err(MTOS_ERR_IS_DIR);
        }
        if write && self.mode(i.attr) & STAT_WRITE == 0 {
            return Err(MTOS_ERR_ACCESS);
        }
        if let Some(&l) = slots.last().filter(|_| write && mode & OTRUNC != 0 && i.first != 0) {
            self.vol()?.free_chain(i.first)?;
            self.update(l, 0, 0)?;
        }
        if let Some(n) = self.fids.get_mut(&fid) {
            n.mode = Some(mode);
        }
        Ok((qid(&slots, i.dir), 0))
    }

    fn create(&mut self, _: ReqCtx, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), MtStatus> {
        if kind & !QID_DIR != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        check_name(name)?;
        let parent = self.node(fid)?.slots.clone();
        let i = self.info(&parent)?;
        if !i.dir {
            return Err(MTOS_ERR_NOT_DIR);
        }
        if self.vol()?.ro() {
            return Err(MTOS_ERR_ACCESS);
        }
        let ents = self.list(i.first)?;
        if ents.iter().any(|e| e.name.eq_ignore_ascii_case(name)) {
            return Err(MTOS_ERR_EXISTS);
        }
        let taken = |s: &[u8; 11]| ents.iter().any(|e| &e.sfn == s);
        let (sfn, long) = match sfn_of(name) {
            Some(s) if !taken(&s) => (s, false),
            _ => (alias(name, taken), true),
        };
        let dir = kind & QID_DIR != 0;
        let (t, d) = self.now();
        let mut first = 0;
        if dir {
            let v = self.vol()?;
            first = v.alloc(None)?;
            v.zero(first)?;
            // A subdirectory's ".." names the root as cluster 0.
            let up = if parent.is_empty() { 0 } else { i.first };
            let mut s = [0u8; SECTOR];
            s[..32].copy_from_slice(&short_entry(b".          ", ATTR_DIR, first, t, d));
            s[32..64].copy_from_slice(&short_entry(b"..         ", ATTR_DIR, up, t, d));
            v.put_sector(v.cluster_lba(first), &s)?;
        }
        let attr = if dir { ATTR_DIR } else { ATTR_ARCHIVE };
        let slots = self.add(i.first, &entries(name, &sfn, long, attr, first, t, d))?;
        let q = qid(&slots, dir);
        self.fids.insert(fid, Node { slots, name: String::from(name), mode: Some(mode) });
        Ok((q, 0))
    }

    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let n = self.node(fid)?;
        if n.mode.is_none() {
            return Err(MTOS_ERR_ACCESS);
        }
        let slots = n.slots.clone();
        let i = self.info(&slots)?;
        if i.dir {
            let ents = self.list(i.first)?;
            let stats: Vec<Stat> = ents.iter().map(|e| self.stat_of(&e.slots, &e.name, &Info::of(e))).collect();
            return dir_read(&stats, offset, out);
        }
        if offset >= i.size as u64 {
            return Ok(0);
        }
        let len = out.len().min((i.size as u64 - offset) as usize);
        self.vol()?.read_at(i.first, offset, &mut out[..len])
    }

    fn write(&mut self, _: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let n = self.node(fid)?;
        let (slots, mode) = (n.slots.clone(), n.mode);
        let Some(m) = mode.filter(|m| m & 3 != OREAD) else {
            return Err(MTOS_ERR_ACCESS);
        };
        let i = self.info(&slots)?;
        let Some(&l) = slots.last().filter(|_| !i.dir) else {
            return Err(MTOS_ERR_IS_DIR);
        };
        let off = if m & OAPPEND != 0 { i.size as u64 } else { offset };
        // FAT files end below 4 GiB.
        let end = off.checked_add(data.len() as u64).filter(|&e| e <= u32::MAX as u64).ok_or(MTOS_ERR_NO_MEM)?;
        let mut first = i.first;
        let v = self.vol()?;
        let mut at = i.size as u64;
        while at < off {
            let k = (off - at).min(ZEROS as u64);
            v.write_at(&mut first, at, &vec![0; k as usize])?;
            at += k;
        }
        v.write_at(&mut first, off, data)?;
        self.update(l, first, end.max(i.size as u64) as u32)?;
        Ok(data.len())
    }

    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        let n = self.node(fid)?;
        let (slots, name) = (n.slots.clone(), n.name.clone());
        let i = self.info(&slots)?;
        *out = self.stat_of(&slots, &name, &i);
        Ok(())
    }

    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }

    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        let n = self.fids.remove(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        if n.slots.is_empty() || self.vol()?.ro() {
            return Err(MTOS_ERR_ACCESS);
        }
        let i = self.info(&n.slots)?;
        if i.dir && !self.list(i.first)?.is_empty() {
            return Err(MTOS_ERR_BUSY);
        }
        if i.first != 0 {
            self.vol()?.free_chain(i.first)?;
        }
        for l in n.slots {
            let v = self.vol()?;
            let mut s = v.sector(l.lba)?;
            s[l.off] = FREE;
            v.put_sector(l.lba, &s)?;
        }
        Ok(())
    }

    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

export_kdrv!(Fat);
