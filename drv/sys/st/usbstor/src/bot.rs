// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A SCSI disk (LUN 0) behind USB Bulk-Only Transport, reached as a
//! client of a sys-xhci server: the device's ep0 and bulk endpoints are
//! files there.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BROKEN_PIPE, MTOS_ERR_IO, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_proto::{MAX_MSIZE, MAXWELEM, Msg, OREAD, ORDWR, OWRITE, Stat, decode};
use sdk_kdrv::Host;

/// The most one SCSI command moves, and one request to the usb server:
/// well inside its msize.
pub const CHUNK: usize = 32 * 1024;

// The fids sys-usbstor uses as the usb server's client.
const ROOT: u32 = 1;
const WALK: u32 = 2;
const EP0: u32 = 3;
const IN: u32 = 4;
const OUT: u32 = 5;

// How long a disk may take to become ready.
const READY_MS: u64 = 10_000;

const TEST_UNIT_READY: u8 = 0x00;
const REQUEST_SENSE: u8 = 0x03;
const INQUIRY: u8 = 0x12;
const MODE_SENSE: u8 = 0x1A;
const READ_CAPACITY: u8 = 0x25;
const READ_10: u8 = 0x28;
const WRITE_10: u8 = 0x2A;
const READ_16: u8 = 0x88;
const WRITE_16: u8 = 0x8A;
const READ_CAPACITY_16: u8 = 0x9E;

enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

// The first Bulk-Only SCSI interface in desc (a device descriptor, then
// its configuration's): its number and bulk IN and OUT endpoints.
fn bot(desc: &[u8]) -> Option<(u8, u8, u8)> {
    let mut at = 18;
    let (mut iface, mut ep_in, mut ep_out) = (None, 0, 0);
    loop {
        let end = at + 1 >= desc.len() || desc[at] < 2;
        if end || desc[at + 1] == 4 {
            if let (Some(i), true, true) = (iface, ep_in != 0, ep_out != 0) {
                return Some((i, ep_in, ep_out));
            }
            if end {
                return None;
            }
        }
        let b = &desc[at..(at + desc[at] as usize).min(desc.len())];
        match b[1] {
            4 if b.len() >= 9 => {
                iface = (b[3] == 0 && b[5..8] == [8, 6, 0x50]).then_some(b[2]);
                (ep_in, ep_out) = (0, 0);
            }
            5 if b.len() >= 7 && iface.is_some() && b[3] & 3 == 2 => match b[2] & 0x80 {
                0 => ep_out = b[2],
                _ => ep_in = b[2],
            },
            _ => {}
        }
        at += desc[at] as usize;
    }
}

fn ep_name(addr: u8) -> String {
    format!("ep{}{}", addr & 0xF, if addr & 0x80 != 0 { "in" } else { "out" })
}

// The usb server, as its client.
struct Usb {
    host: Host,
    chan: u64,
}

impl Usb {
    fn walk(&self, fid: u32, new_fid: u32, names: &[&str]) -> Result<(), MtStatus> {
        let mut w = [""; MAXWELEM];
        w[..names.len()].copy_from_slice(names);
        let m = Msg::Twalk { fid, new_fid, nwname: names.len() as u16, wname: w };
        match decode(&self.host.call(self.chan, &m)?, MAX_MSIZE)? {
            (_, Msg::Rwalk(r)) if r.nwqid as usize == names.len() => Ok(()),
            _ => Err(MTOS_ERR_NOT_FOUND),
        }
    }

    fn open(&self, fid: u32, mode: u8) -> Result<(), MtStatus> {
        self.host.call(self.chan, &Msg::Topen { fid, mode }).map(|_| ())
    }

    fn clunk(&self, fid: u32) {
        let _ = self.host.call(self.chan, &Msg::Tclunk { fid });
    }

    fn read(&self, fid: u32, offset: u64, count: usize) -> Result<Vec<u8>, MtStatus> {
        let m = Msg::Tread { fid, offset, count: count as u32 };
        match decode(&self.host.call(self.chan, &m)?, MAX_MSIZE)? {
            (_, Msg::Rread { data }) => Ok(data.to_vec()),
            _ => Err(MTOS_ERR_IO),
        }
    }

    fn write(&self, fid: u32, data: &[u8]) -> Result<usize, MtStatus> {
        match decode(&self.host.call(self.chan, &Msg::Twrite { fid, offset: 0, data })?, MAX_MSIZE)? {
            (_, Msg::Rwrite { count }) => Ok(count as usize),
            _ => Err(MTOS_ERR_IO),
        }
    }

    // All of the file at path from the root, read through WALK.
    fn slurp(&self, path: &[&str]) -> Result<Vec<u8>, MtStatus> {
        self.walk(ROOT, WALK, path)?;
        let r = self.open(WALK, OREAD).and_then(|_| {
            let mut v = Vec::new();
            loop {
                let b = self.read(WALK, v.len() as u64, CHUNK)?;
                if b.is_empty() {
                    return Ok(v);
                }
                v.extend_from_slice(&b);
            }
        });
        self.clunk(WALK);
        r
    }

    // The slot and Bulk-Only interface of the first device that has one,
    // or of slot dev only.
    fn find(&self, dev: Option<u8>) -> Result<(String, (u8, u8, u8)), MtStatus> {
        let d = self.slurp(&[])?;
        let mut at = 0;
        while at < d.len() {
            let (st, n) = Stat::decode(&d[at..])?;
            at += n;
            if dev.is_some_and(|s| st.name() != format!("{s}")) {
                continue;
            }
            if let Some(b) = bot(&self.slurp(&[st.name(), "desc"])?) {
                return Ok((String::from(st.name()), b));
            }
        }
        Err(MTOS_ERR_NOT_FOUND)
    }
}

pub struct Disk {
    usb: Usb,
    iface: u8,
    ep_in: u8,
    ep_out: u8,
    tag: u32,
    pub slot: String,
    pub blocks: u64,
    pub bsize: usize,
    pub ro: bool,
}

impl Disk {
    /// Finds the disk on the usb server behind chan (the first, or the
    /// one in slot dev) and brings it up.
    pub fn open(host: Host, chan: u64, dev: Option<u8>) -> Result<Disk, MtStatus> {
        let usb = Usb { host, chan };
        host.call(chan, &Msg::Tattach { fid: ROOT, args: b"" })?;
        let r = usb.find(dev);
        let mut d = Disk { usb, iface: 0, ep_in: 0, ep_out: 0, tag: 0, slot: String::new(), blocks: 0, bsize: 0, ro: false };
        let (slot, (iface, ep_in, ep_out)) = match r {
            Ok(f) => f,
            Err(e) => {
                d.usb.clunk(ROOT);
                return Err(e);
            }
        };
        (d.slot, d.iface, d.ep_in, d.ep_out) = (slot, iface, ep_in, ep_out);
        // On error d's Drop clunks what was walked.
        let u = &d.usb;
        let r = [(EP0, String::from("ep0"), ORDWR), (IN, ep_name(ep_in), OREAD), (OUT, ep_name(ep_out), OWRITE)]
            .iter()
            .try_for_each(|(fid, name, mode)| u.walk(ROOT, *fid, &[&d.slot, name]).and_then(|_| u.open(*fid, *mode)));
        u.clunk(ROOT);
        r?;
        d.start()?;
        Ok(d)
    }

    // Ready, sized and checked for write protection.
    fn start(&mut self) -> Result<(), MtStatus> {
        let mut b = [0u8; 36];
        self.scsi(&[INQUIRY, 0, 0, 0, 36, 0], Data::In(&mut b))?;
        // The first commands report the power-on unit attention.
        let end = self.usb.host.time().0 + READY_MS * 1_000_000;
        while self.scsi(&[TEST_UNIT_READY, 0, 0, 0, 0, 0], Data::None).is_err() {
            if self.usb.host.time().0 > end {
                return Err(MTOS_ERR_IO);
            }
            self.usb.host.sleep_ms(100);
        }
        let mut c = [0u8; 8];
        self.scsi(&[READ_CAPACITY, 0, 0, 0, 0, 0, 0, 0, 0, 0], Data::In(&mut c))?;
        let (mut last, mut bsize) = (be32(&c, 0) as u64, be32(&c, 4));
        if last == u32::MAX as u64 {
            let mut c = [0u8; 32];
            let mut cb = [0u8; 16];
            (cb[0], cb[1], cb[13]) = (READ_CAPACITY_16, 0x10, 32);
            self.scsi(&cb, Data::In(&mut c))?;
            (last, bsize) = ((be32(&c, 0) as u64) << 32 | be32(&c, 4) as u64, be32(&c, 8));
        }
        if bsize == 0 || bsize as usize > CHUNK || !bsize.is_power_of_two() {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        (self.blocks, self.bsize) = (last + 1, bsize as usize);
        // Not every device has a mode page to give: then it is writable.
        let mut m = [0u8; 4];
        if self.scsi(&[MODE_SENSE, 0, 0x3F, 0, 4, 0], Data::In(&mut m)).is_ok() {
            self.ro = m[2] & 0x80 != 0;
        }
        Ok(())
    }

    fn clear_halt(&self, ep: u8) -> Result<(), MtStatus> {
        self.usb.write(EP0, &[0x02, 1, 0, 0, ep, 0, 0, 0]).map(|_| ())
    }

    // Bulk-Only Mass Storage Reset, then both endpoints' halts cleared.
    fn reset(&self) {
        let _ = self.usb.write(EP0, &[0x21, 0xFF, 0, 0, self.iface, 0, 0, 0]);
        let _ = self.clear_halt(self.ep_in);
        let _ = self.clear_halt(self.ep_out);
    }

    // CBW, data, CSW: the CSW's status and the data bytes moved. A stalled
    // data phase is cleared and the CSW still read.
    fn transport(&mut self, cb: &[u8], data: Data) -> Result<(u8, usize), MtStatus> {
        self.tag = self.tag.wrapping_add(1);
        let (len, flags) = match &data {
            Data::None => (0, 0),
            Data::In(b) => (b.len(), 0x80),
            Data::Out(b) => (b.len(), 0),
        };
        let mut cbw = [0u8; 31];
        cbw[..4].copy_from_slice(b"USBC");
        cbw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        (cbw[12], cbw[14]) = (flags, cb.len() as u8);
        cbw[15..15 + cb.len()].copy_from_slice(cb);
        if self.usb.write(OUT, &cbw)? != cbw.len() {
            return Err(MTOS_ERR_IO);
        }
        let mut n = 0;
        let r = match data {
            Data::None => Ok(()),
            Data::In(b) => loop {
                let want = (b.len() - n).min(CHUNK);
                if want == 0 {
                    break Ok(());
                }
                match self.usb.read(IN, 0, want) {
                    Ok(got) => {
                        let k = got.len().min(want);
                        b[n..n + k].copy_from_slice(&got[..k]);
                        n += k;
                        if k < want {
                            break Ok(());
                        }
                    }
                    Err(e) => break Err((e, self.ep_in)),
                }
            },
            Data::Out(b) => loop {
                let c = &b[n..(n + CHUNK).min(b.len())];
                if c.is_empty() {
                    break Ok(());
                }
                match self.usb.write(OUT, c) {
                    Ok(k) => n += k.min(c.len()),
                    Err(e) => break Err((e, self.ep_out)),
                }
            },
        };
        match r {
            Err((MTOS_ERR_BROKEN_PIPE, ep)) => self.clear_halt(ep)?,
            Err((e, _)) => return Err(e),
            Ok(()) => {}
        }
        let csw = match self.usb.read(IN, 0, 13) {
            Err(MTOS_ERR_BROKEN_PIPE) => {
                self.clear_halt(self.ep_in)?;
                self.usb.read(IN, 0, 13)?
            }
            r => r?,
        };
        if csw.len() != 13 || &csw[..4] != b"USBS" || csw[4..8] != self.tag.to_le_bytes() {
            return Err(MTOS_ERR_IO);
        }
        Ok((csw[12], n))
    }

    // One SCSI command; returns the data bytes moved. A failed one has its
    // sense read, which clears it; a transport failure or phase error
    // resets the device.
    fn scsi(&mut self, cb: &[u8], data: Data) -> Result<usize, MtStatus> {
        match self.transport(cb, data) {
            Ok((0, n)) => Ok(n),
            Ok((1, _)) => {
                let mut s = [0u8; 18];
                if self.transport(&[REQUEST_SENSE, 0, 0, 0, 18, 0], Data::In(&mut s)).is_err() {
                    self.reset();
                }
                Err(MTOS_ERR_IO)
            }
            _ => {
                self.reset();
                Err(MTOS_ERR_IO)
            }
        }
    }

    // READ or WRITE of n blocks at lba: the 10-byte command while it
    // reaches, else the 16-byte one.
    fn rw(&mut self, write: bool, lba: u64, data: Data) -> Result<usize, MtStatus> {
        let len = match &data {
            Data::In(b) => b.len(),
            Data::Out(b) => b.len(),
            Data::None => 0,
        };
        let n = (len / self.bsize) as u32;
        let mut cb = [0u8; 16];
        let cb = if lba + n as u64 <= 1 << 32 {
            cb[0] = if write { WRITE_10 } else { READ_10 };
            cb[2..6].copy_from_slice(&(lba as u32).to_be_bytes());
            cb[7..9].copy_from_slice(&(n as u16).to_be_bytes());
            &cb[..10]
        } else {
            cb[0] = if write { WRITE_16 } else { READ_16 };
            cb[2..10].copy_from_slice(&lba.to_be_bytes());
            cb[10..14].copy_from_slice(&n.to_be_bytes());
            &cb[..]
        };
        if self.scsi(cb, data)? != len {
            return Err(MTOS_ERR_IO);
        }
        Ok(len)
    }

    /// Whole blocks from lba into out, at most CHUNK bytes.
    pub fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        self.rw(false, lba, Data::In(out))
    }

    /// Whole blocks of data to lba, at most CHUNK bytes.
    pub fn write(&mut self, lba: u64, data: &[u8]) -> Result<usize, MtStatus> {
        self.rw(true, lba, Data::Out(data))
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        for f in [EP0, IN, OUT] {
            self.usb.clunk(f);
        }
    }
}
