// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \dev\dt\: the device tree's enabled devices, read-only. One directory
//! per device, named by its path without the leading '/' and with '/' as
//! '.' (soc.serial@7e215040), holding compatible (one string per line,
//! most specific first), reg ("addr len" lines, CPU physical, hex) and
//! interrupts ("intid trigger" lines: the GIC INTID, then edge-rising,
//! edge-falling, level-high or level-low) and mac (its local-mac-address
//! as 12 hex digits, empty if it has none).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_IS_DIR, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use mtoskrnl_hal_core::DtDevice;
use mtoskrnl_msg::{Endpoint, Served};

const FILES: [&str; 4] = ["compatible", "reg", "interrupts", "mac"];

// A qid path: 0 the root; a device's directory (i + 1) << 3, its files
// that plus 1 to 4.
fn dir(i: usize) -> u64 {
    (i as u64 + 1) << 3
}

pub struct Dt {
    // Each device's name and its files' text.
    devs: Vec<(String, [Vec<u8>; 4])>,
    fids: BTreeMap<u32, u64>,
}

static DT: Served<Dt> = Served::new(Dt::new());

/// The endpoint for \dev\dt\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&DT)
}

/// What \dev\dt\ serves from now on.
pub fn set(devs: &[DtDevice]) {
    DT.with(|d| d.set(devs));
}

fn trigger(flags: u32) -> String {
    match flags {
        1 => "edge-rising".into(),
        2 => "edge-falling".into(),
        4 => "level-high".into(),
        8 => "level-low".into(),
        f => format!("{f:#x}"),
    }
}

fn qid(path: u64) -> Qid {
    let kind = if path & 7 == 0 { QID_DIR } else { QID_FILE };
    Qid { kind, version: 0, path }
}

impl Dt {
    pub const fn new() -> Dt {
        Dt { devs: Vec::new(), fids: BTreeMap::new() }
    }

    pub fn set(&mut self, devs: &[DtDevice]) {
        self.devs.clear();
        for d in devs {
            let name = d.path.strip_prefix('/').unwrap_or(&d.path).replace('/', ".");
            if name.is_empty() || self.devs.iter().any(|(n, _)| *n == name) {
                continue;
            }
            let mut c = String::new();
            for s in &d.compatible {
                c += &format!("{s}\n");
            }
            let mut r = String::new();
            for (a, len) in &d.reg {
                r += &format!("{a:#x} {len:#x}\n");
            }
            let mut irq = String::new();
            for i in &d.interrupts {
                irq += &format!("{} {}\n", i.intid, trigger(i.flags));
            }
            let mut mac = String::new();
            if let Some(m) = d.mac {
                mac = m.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n";
            }
            self.devs.push((name, [c.into_bytes(), r.into_bytes(), irq.into_bytes(), mac.into_bytes()]));
        }
    }

    fn fid(&self, fid: u32) -> Result<u64, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    // The file at path, if it is one.
    fn data(&self, path: u64) -> Option<&[u8]> {
        let (i, f) = ((path >> 3).checked_sub(1)? as usize, (path & 7) as usize);
        Some(&self.devs.get(i)?.1.get(f.checked_sub(1)?)?[..])
    }

    fn stat_of(&self, path: u64) -> Stat {
        let (name, len) = match (path >> 3).checked_sub(1).and_then(|i| self.devs.get(i as usize)) {
            None => ("", 0),
            Some((n, _)) if path & 7 == 0 => (n.as_str(), 0),
            Some(_) => (FILES[(path & 7) as usize - 1], self.data(path).map_or(0, |d| d.len())),
        };
        let mut s = Stat::new(qid(path), STAT_READ, len as u64, 0);
        let _ = s.set_name(name);
        s
    }
}

impl Default for Dt {
    fn default() -> Dt {
        Dt::new()
    }
}

impl Server for Dt {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, 0);
        Ok(qid(0))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut at = self.fid(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            let next = match at {
                0 => self.devs.iter().position(|(x, _)| x == n).map(dir),
                p if p & 7 == 0 => FILES.iter().position(|x| x == n).map(|f| p | (f as u64 + 1)),
                _ => None,
            };
            let Some(p) = next else {
                break;
            };
            at = p;
            w.wqid[w.nwqid as usize] = qid(p);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        Ok((qid(self.fid(fid)?), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let p = self.fid(fid)?;
        if p == 0 {
            let v: Vec<Stat> = (0..self.devs.len()).map(|i| self.stat_of(dir(i))).collect();
            return dir_read(&v, offset, out);
        }
        if p & 7 == 0 {
            let v: Vec<Stat> = (1..=4).map(|f| self.stat_of(p | f)).collect();
            return dir_read(&v, offset, out);
        }
        let d = self.data(p).ok_or(MTOS_ERR_NOT_FOUND)?;
        let rest = d.get(offset.min(d.len() as u64) as usize..).unwrap_or(&[]);
        let n = rest.len().min(out.len());
        out[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        if self.fid(fid)? & 7 == 0 {
            return Err(MTOS_ERR_IS_DIR);
        }
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = self.stat_of(self.fid(fid)?);
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid);
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

#[cfg(test)]
mod tests;
