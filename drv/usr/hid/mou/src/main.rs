// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-mou.exe: the first USB mouse on \srv\usb0, by the HID boot
//! protocol, as \srv\<srv> (mou0): a root holding data, where a read
//! blocks for the mouse's next report and gives it as one line,
//! `m <dx> <dy> <buttons> <msec>`: the motion since the last, buttons as
//! Plan 9 counts them (1 left, 2 middle, 4 right) and the monotonic clock.
//! A read blocks the one request loop, so one reader at a time.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MtStatus};
use base_proto::{OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use sdk_std::{eprintln, println};
use sdk_udrv::Device;
use sdk_udrv::usb::{self, Iface};

sdk_std::exe!(main);

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const FILE: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

// How long to wait after the endpoint had nothing, so other requests get
// to sys-xhci, which serves one at a time.
const POLL_NS: u64 = 10_000_000;

// HID: interface class, boot subclass, mouse; class requests.
const BOOT_MOUSE: (u8, u8, u8) = (3, 1, 2);
const SET_IDLE: u8 = 0x0A;
const SET_PROTOCOL: u8 = 0x0B;

struct Mou {
    usb: Iface,
    // fid -> at data
    fids: BTreeMap<u32, bool>,
}

impl Mou {
    // The next report, as a line; the endpoint gives up after a few ms
    // with nothing to say.
    fn next(&mut self) -> Result<String, MtStatus> {
        let mut r = [0u8; 8];
        loop {
            match self.usb.ep.read(0, &mut r) {
                Ok(n) if n >= 3 => break,
                Ok(_) => {}
                Err(MTOS_ERR_TIMEOUT) => sdk_std::sleep(POLL_NS),
                Err(e) => return Err(e),
            }
        }
        // USB counts left, right, middle.
        let b = r[0] & 1 | (r[0] >> 1 & 1) << 2 | (r[0] >> 2 & 1) << 1;
        let ms = sdk_std::time().map_or(0, |t| t.0 / 1_000_000);
        Ok(format!("m {} {} {} {}\n", r[1] as i8, r[2] as i8, b, ms))
    }

    fn get(&self, fid: u32) -> Result<bool, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn entry(data: bool) -> Stat {
        if !data {
            return Stat::new(ROOT, STAT_READ, 0, 0);
        }
        let mut s = Stat::new(FILE, STAT_READ, 0, 0);
        let _ = s.set_name("data");
        s
    }
}

impl Server for Mou {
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
        let mut data = self.get(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if data || *n != "data" {
                break;
            }
            data = true;
            w.wqid[w.nwqid as usize] = FILE;
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, data);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let data = self.get(fid)?;
        if mode & 3 != OREAD {
            return Err(MTOS_ERR_ACCESS);
        }
        Ok((if data { FILE } else { ROOT }, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if !self.get(fid)? {
            return dir_read(&[Mou::entry(true)], offset, out);
        }
        let line = self.next()?;
        let n = out.len().min(line.len());
        out[..n].copy_from_slice(&line.as_bytes()[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = Mou::entry(self.get(fid)?);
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

// The mouse, in the boot protocol, reporting only changes.
fn open() -> Result<Iface, MtStatus> {
    let usb = usb::find(BOOT_MOUSE)?;
    usb.request(SET_PROTOCOL, 0)?;
    let _ = usb.request(SET_IDLE, 0);
    Ok(usb)
}

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-mou: bad arguments: error {e}");
            return 1;
        }
    };
    let usb = match open() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("udrv-mou: {}: error {e}", dev.srv);
            return 1;
        }
    };
    println!("udrv-mou: {}: {}", dev.srv, usb.dir);
    let mut m = Mou { usb, fids: BTreeMap::new() };
    match sdk_udrv::serve(&dev.srv, &mut m) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-mou: {}: error {e}", dev.srv);
            1
        }
    }
}
