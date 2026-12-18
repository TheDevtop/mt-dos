// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-ps2kbd.sys: the i8042 keyboard on ports 0x60/0x64 and IRQ 1, as
//! \srv\kbd0: a root holding data, which reads typed text (US layout,
//! UTF-8), blocking until there is some. Set 1 scancodes, the
//! controller translating.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_NOT_FOUND, DOS_ERR_TIMEOUT, DOS_ERR_WOULD_BLOCK, DosStatus};
use base_proto::{OREAD, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, Server, Stat, WalkResult, dir_read};
use sdk_kdrv::{Driver, Host, export_kdrv};

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const CMD: u16 = 0x64;
// Status bits.
const OUT_FULL: u8 = 1;
const IN_FULL: u8 = 2;

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const FILE: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

// Scancodes from the isr to the translator: one producer (the isr), one
// consumer (reads, under the sdk's lock).
const RING: usize = 256;
static RAW: [AtomicU8; RING] = [const { AtomicU8::new(0) }; RING];
static HEAD: AtomicUsize = AtomicUsize::new(0);
static TAIL: AtomicUsize = AtomicUsize::new(0);

fn push(b: u8) {
    let h = HEAD.load(Ordering::Relaxed);
    if h.wrapping_sub(TAIL.load(Ordering::Acquire)) == RING {
        return;
    }
    RAW[h % RING].store(b, Ordering::Relaxed);
    HEAD.store(h.wrapping_add(1), Ordering::Release);
}

fn pop() -> Option<u8> {
    let t = TAIL.load(Ordering::Relaxed);
    if t == HEAD.load(Ordering::Acquire) {
        return None;
    }
    let b = RAW[t % RING].load(Ordering::Relaxed);
    TAIL.store(t.wrapping_add(1), Ordering::Release);
    Some(b)
}

fn isr() -> bool {
    let Some(h) = sdk_kdrv::host() else {
        return false;
    };
    match h.port_read_u8(STATUS) {
        Ok(s) if s & OUT_FULL != 0 => {}
        _ => return false,
    }
    match h.port_read_u8(DATA) {
        Ok(b) => {
            push(b);
            true
        }
        Err(_) => false,
    }
}

// Set 1 make codes 0x00-0x39, US layout; 0 is a key with no text.
const PLAIN: &[u8; 58] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFT: &[u8; 58] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";
const LSHIFT: u8 = 0x2A;
const RSHIFT: u8 = 0x36;
const CTRL: u8 = 0x1D;
const CAPS: u8 = 0x3A;
const E0: u8 = 0xE0;
// Controller and keyboard answers, not keys.
const ACK: u8 = 0xFA;
const RESEND: u8 = 0xFE;

struct Kbd {
    shift: bool,
    ctrl: bool,
    caps: bool,
    // The last byte was the E0 prefix.
    e0: bool,
    text: VecDeque<u8>,
    // fid -> at data
    fids: BTreeMap<u32, bool>,
}

impl Kbd {
    // Turns what the isr has gathered into text.
    fn translate(&mut self) {
        while let Some(b) = pop() {
            if b == E0 {
                self.e0 = true;
                continue;
            }
            let (e0, up, code) = (core::mem::take(&mut self.e0), b & 0x80 != 0, b & 0x7F);
            if b == ACK || b == RESEND {
                continue;
            }
            match code {
                LSHIFT | RSHIFT if !e0 => self.shift = !up,
                CTRL => self.ctrl = !up,
                CAPS if !up => self.caps = !self.caps,
                // Cursor and other extended keys have no text.
                _ if up || e0 || code as usize >= PLAIN.len() => {}
                _ => {
                    let c = PLAIN[code as usize];
                    let upper = self.shift != (self.caps && c.is_ascii_lowercase());
                    let c = if upper { SHIFT[code as usize] } else { c };
                    if c == 0 {
                        continue;
                    }
                    self.text.push_back(if self.ctrl && c.is_ascii_alphabetic() { c & 0x1F } else { c });
                }
            }
        }
    }

    fn get(&self, fid: u32) -> Result<bool, DosStatus> {
        self.fids.get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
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

fn wait(h: &Host, bit: u8, set: bool) -> Result<(), DosStatus> {
    for _ in 0..100_000 {
        if (h.port_read_u8(STATUS)? & bit != 0) == set {
            return Ok(());
        }
    }
    Err(DOS_ERR_TIMEOUT)
}

fn command(h: &Host, port: u16, b: u8) -> Result<(), DosStatus> {
    wait(h, IN_FULL, false)?;
    h.port_write_u8(port, b)
}

// Turns on the keyboard's interrupt and scancode translation, with its
// clock running, and has it scan.
fn setup(h: &Host) -> Result<(), DosStatus> {
    // No controller: the bus floats.
    if h.port_read_u8(STATUS)? == 0xFF {
        return Err(DOS_ERR_NOT_FOUND);
    }
    for _ in 0..16 {
        if h.port_read_u8(STATUS)? & OUT_FULL == 0 {
            break;
        }
        h.port_read_u8(DATA)?;
    }
    command(h, CMD, 0x20)?;
    wait(h, OUT_FULL, true)?;
    let cfg = h.port_read_u8(DATA)?;
    command(h, CMD, 0x60)?;
    command(h, DATA, (cfg | 0x01 | 0x40) & !0x10)?;
    command(h, DATA, 0xF4)
}

impl Driver for Kbd {
    const NAME: &'static str = "sys-ps2kbd";

    fn init(host: Host, _: &[u8]) -> Result<Kbd, DosStatus> {
        setup(&host)?;
        host.register_irq(1, isr)?;
        // A byte that came while IRQ 1 was masked keeps the line up, and
        // an edge-triggered IRQ would never come again.
        for _ in 0..16 {
            if host.port_read_u8(STATUS)? & OUT_FULL == 0 {
                break;
            }
            host.port_read_u8(DATA)?;
        }
        host.publish("kbd0")?;
        Ok(Kbd { shift: false, ctrl: false, caps: false, e0: false, text: VecDeque::new(), fids: BTreeMap::new() })
    }
}

impl Server for Kbd {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, if v == PROTO_VERSION { PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.insert(fid, false);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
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
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), DosStatus> {
        let data = self.get(fid)?;
        if mode & 3 != OREAD {
            return Err(DOS_ERR_ACCESS);
        }
        Ok((if data { FILE } else { ROOT }, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    // Parked by the sdk while there is no text; the isr's wake serves it
    // again.
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if !self.get(fid)? {
            return dir_read(&[Kbd::entry(true)], offset, out);
        }
        self.translate();
        if self.text.is_empty() {
            return Err(DOS_ERR_WOULD_BLOCK);
        }
        let n = out.len().min(self.text.len());
        for (o, b) in out.iter_mut().zip(self.text.drain(..n)) {
            *o = b;
        }
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        *out = Kbd::entry(self.get(fid)?);
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid);
        Err(DOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

export_kdrv!(Kbd);
