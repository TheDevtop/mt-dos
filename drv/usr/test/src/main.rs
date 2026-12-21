// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-test.exe: test-qemu's Ring 3 driver, which sm.exe starts from
//! \cfg\drivers.toml in a clean namespace with MTOS_CAP_HW_ACCESS. It
//! tries what sdk-udrv gives a driver and serves what it found as
//! \srv\<srv>\status, one line per check: DMA memory written, synced and
//! read back; MtMapDevice refusing RAM; and, given its device's registers
//! and a cfg word check=<offset>,<value>, that register read through
//! MtMapDevice.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::{OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use sdk_std::eprintln;
use sdk_udrv::{Device, Dma, Mmio};

sdk_std::exe!(main);

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const STATUS: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

fn dma() -> &'static str {
    let Ok(d) = Dma::alloc(8192, u64::MAX) else {
        return "dma failed";
    };
    let pattern: Vec<u8> = (0..d.len()).map(|i| (i * 7) as u8).collect();
    d.write(0, &pattern);
    let mut back = alloc::vec![0u8; d.len()];
    let synced = d.sync_to_device(0, d.len()).and_then(|_| d.sync_from_device(0, d.len()));
    d.read(0, &mut back);
    match synced.is_ok() && back == pattern && d.phys() != 0 && d.phys() % 4096 == 0 {
        true => "dma ok",
        false => "dma failed",
    }
}

// The kernel will not map RAM as a device: try the DMA block's own frames.
fn ram() -> &'static str {
    let Ok(d) = Dma::alloc(4096, u64::MAX) else {
        return "ram failed";
    };
    match Mmio::map(d.phys(), 4096) {
        Err(MTOS_ERR_ACCESS) => "ram refused",
        _ => "ram mapped",
    }
}

fn mmio(dev: &Device) -> String {
    let check = dev.cfg.iter().find_map(|c| c.strip_prefix("check="));
    let (Some(&(pa, len)), Some(check)) = (dev.reg.first(), check) else {
        return String::from("mmio none");
    };
    let num = |s: &str| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok();
    let Some((off, want)) = check.split_once(',').and_then(|(o, v)| Some((num(o)?, num(v)?))) else {
        return String::from("mmio bad check");
    };
    match Mmio::map(pa, len as usize) {
        Ok(m) if off + 4 <= len as usize && m.read32(off) as usize == want => String::from("mmio ok"),
        Ok(_) => String::from("mmio wrong"),
        Err(e) => format!("mmio error {e}"),
    }
}

struct Status {
    text: String,
    // fid -> at status
    fids: BTreeMap<u32, bool>,
}

impl Status {
    fn get(&self, fid: u32) -> Result<bool, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn entry(&self, file: bool) -> Stat {
        if !file {
            return Stat::new(ROOT, STAT_READ, 0, 0);
        }
        let mut s = Stat::new(STATUS, STAT_READ, self.text.len() as u64, 0);
        let _ = s.set_name("status");
        s
    }
}

impl Server for Status {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, false);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut file = self.get(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if file || *n != "status" {
                break;
            }
            file = true;
            w.wqid[w.nwqid as usize] = STATUS;
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, file);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let file = self.get(fid)?;
        if mode & 3 != OREAD {
            return Err(MTOS_ERR_ACCESS);
        }
        Ok((if file { STATUS } else { ROOT }, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if !self.get(fid)? {
            return dir_read(&[self.entry(true)], offset, out);
        }
        let b = self.text.as_bytes();
        let at = offset.min(b.len() as u64) as usize;
        let n = out.len().min(b.len() - at);
        out[..n].copy_from_slice(&b[at..at + n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = self.entry(self.get(fid)?);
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

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-test: bad arguments: error {e}");
            return 1;
        }
    };
    let text = format!("{}\n{}\n{}\n", dma(), ram(), mmio(&dev));
    let mut s = Status { text, fids: BTreeMap::new() };
    match sdk_udrv::serve(&dev.srv, &mut s) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-test: {}: error {e}", dev.srv);
            1
        }
    }
}
