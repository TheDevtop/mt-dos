// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-kbd.exe: the first USB keyboard on \srv\usb0, by the HID boot
//! protocol, as \srv\<srv> (kbd1): a root holding data, which reads typed
//! text (US layout, UTF-8), blocking until there is some. A held key
//! repeats. The kernel feeds every kbd<n> into \dev\cons. A read blocks
//! the one request loop, so the feeder is its only client in practice.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};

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

// HID: interface class, boot subclass, keyboard; class requests.
const BOOT_KBD: (u8, u8, u8) = (3, 1, 1);
const SET_IDLE: u8 = 0x0A;
const SET_PROTOCOL: u8 = 0x0B;

// Usages 0x04-0x38, US layout; 0 is a key with no text.
const FIRST: u8 = 0x04;
const PLAIN: &[u8; 53] = b"abcdefghijklmnopqrstuvwxyz1234567890\r\x1b\x08\t -=[]\\\0;'`,./";
const SHIFT: &[u8; 53] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()\r\x1b\x08\t _+{}|\0:\"~<>?";
const CAPS: u8 = 0x39;
// A report of these says too many keys are down.
const ROLLOVER: u8 = 0x01;
const CTRL: u8 = 0x11;
const SHIFTS: u8 = 0x22;

// ms: how long a key is held before it repeats, then how often.
const DELAY_MS: u64 = 500;
const RATE_MS: u64 = 33;

struct Kbd {
    usb: Iface,
    caps: bool,
    // The modifier byte and keys of the last report.
    mods: u8,
    down: [u8; 6],
    // The key that repeats, and when next.
    held: Option<(u8, u64)>,
    text: VecDeque<u8>,
    // fid -> at data
    fids: BTreeMap<u32, bool>,
}

fn now_ms() -> u64 {
    sdk_std::time().map_or(0, |t| t.0 / 1_000_000)
}

impl Kbd {
    // Waits for a report or a repeat, whichever comes; the endpoint gives
    // up after a few ms with nothing to say.
    fn poll(&mut self) -> Result<(), MtStatus> {
        let mut r = [0u8; 8];
        match self.usb.ep.read(0, &mut r) {
            Ok(8) => self.report(&r),
            Ok(_) => {}
            Err(MTOS_ERR_TIMEOUT) => sdk_std::sleep(POLL_NS),
            Err(e) => return Err(e),
        }
        if let Some((k, at)) = self.held
            && now_ms() >= at
        {
            self.key(k);
            self.held = Some((k, now_ms() + RATE_MS));
        }
        Ok(())
    }

    fn report(&mut self, r: &[u8; 8]) {
        let keys: [u8; 6] = [r[2], r[3], r[4], r[5], r[6], r[7]];
        if keys.contains(&ROLLOVER) {
            return;
        }
        self.mods = r[0];
        for k in keys {
            if k != 0 && !self.down.contains(&k) && self.key(k) {
                self.held = Some((k, now_ms() + DELAY_MS));
            }
        }
        if self.held.is_some_and(|(k, _)| !keys.contains(&k)) {
            self.held = None;
        }
        self.down = keys;
    }

    // Types key k; false if it has no text.
    fn key(&mut self, k: u8) -> bool {
        if k == CAPS {
            self.caps = !self.caps;
            return false;
        }
        let Some(i) = k.checked_sub(FIRST).map(usize::from).filter(|&i| i < PLAIN.len()) else {
            return false;
        };
        let c = PLAIN[i];
        let upper = (self.mods & SHIFTS != 0) != (self.caps && c.is_ascii_lowercase());
        let c = if upper { SHIFT[i] } else { c };
        if c == 0 {
            return false;
        }
        self.text.push_back(if self.mods & CTRL != 0 && c.is_ascii_alphabetic() { c & 0x1F } else { c });
        true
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

impl Server for Kbd {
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
            return dir_read(&[Kbd::entry(true)], offset, out);
        }
        while self.text.is_empty() {
            self.poll()?;
        }
        let n = out.len().min(self.text.len());
        for (o, c) in out.iter_mut().zip(self.text.drain(..n)) {
            *o = c;
        }
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = Kbd::entry(self.get(fid)?);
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

// The keyboard, in the boot protocol, reporting only changes.
fn open() -> Result<Iface, MtStatus> {
    let usb = usb::find(BOOT_KBD)?;
    usb.request(SET_PROTOCOL, 0)?;
    // Optional for a keyboard: one that stalls it reports changes anyway.
    let _ = usb.request(SET_IDLE, 0);
    Ok(usb)
}

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-kbd: bad arguments: error {e}");
            return 1;
        }
    };
    let usb = match open() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("udrv-kbd: {}: error {e}", dev.srv);
            return 1;
        }
    };
    println!("udrv-kbd: {}: {}", dev.srv, usb.dir);
    let mut k = Kbd { usb, caps: false, mods: 0, down: [0; 6], held: None, text: VecDeque::new(), fids: BTreeMap::new() };
    match sdk_udrv::serve(&dev.srv, &mut k) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-kbd: {}: error {e}", dev.srv);
            1
        }
    }
}
