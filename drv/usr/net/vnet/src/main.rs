// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-vnet.exe: a virtio network device on virtio-mmio (version 2,
//! virtio 1.x), as \srv\<srv> (ether0) through sdk_udrv::ether. Polled:
//! a receive queue kept full of buffers and a transmit queue used one
//! frame at a time. sm.exe gives it the first "virtio,mmio" window in the
//! device tree; one holding no network device is refused.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use base_abi::{MTOS_ERR_IO, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MtStatus};
use sdk_std::{eprintln, println};
use sdk_udrv::ether::{self, MTU, Nic};
use sdk_udrv::{Device, Dma, Mmio};

sdk_std::exe!(main);

// virtio-mmio registers.
const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DEV_FEAT: usize = 0x010;
const DEV_FEAT_SEL: usize = 0x014;
const DRV_FEAT: usize = 0x020;
const DRV_FEAT_SEL: usize = 0x024;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const STATUS: usize = 0x070;
const QUEUE_DESC: usize = 0x080;
const QUEUE_AVAIL: usize = 0x090;
const QUEUE_USED: usize = 0x0a0;
const CONFIG: usize = 0x100;

const VIRT: u32 = 0x7472_6976;
const NET: u32 = 1;
const ACK: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;
// VIRTIO_NET_F_MAC in word 0, VIRTIO_F_VERSION_1 in word 1.
const F_MAC: u32 = 1 << 5;
const F_VERSION_1: u32 = 1 << 0;

const RX: u32 = 0;
const TX: u32 = 1;
// Entries per queue; a queue's rings fit one page: descriptors at 0,
// the driver ring at AVAIL, the device ring at USED.
const Q: usize = 16;
const AVAIL: usize = 256;
const USED: usize = 512;
const DESC_WRITE: u32 = 2;
// virtio_net_hdr with VIRTIO_F_VERSION_1, before every frame.
const HDR: usize = 12;
const BUF: usize = 2048;

// ms: how long a read waits for a frame, a send for the device.
const RECV_MS: u64 = 10;
const SEND_MS: u64 = 100;

struct Queue {
    ring: Dma,
    bufs: Dma,
    // The next driver ring index, and the device ring index seen.
    avail: u16,
    used: u16,
}

impl Queue {
    fn new() -> Result<Queue, MtStatus> {
        // Below 4 GiB: the descriptors take 64-bit addresses, but some
        // platforms' DMA does not.
        Ok(Queue {
            ring: Dma::alloc(4096, u32::MAX as u64)?,
            bufs: Dma::alloc(Q * BUF, u32::MAX as u64)?,
            avail: 0,
            used: 0,
        })
    }

    // Descriptor i: buffer i, len bytes, written by the device if write.
    fn desc(&self, i: usize, len: usize, write: bool) {
        let pa = self.bufs.phys() + (i * BUF) as u64;
        let d = 16 * i;
        self.ring.write32(d, pa as u32);
        self.ring.write32(d + 4, (pa >> 32) as u32);
        self.ring.write32(d + 8, len as u32);
        self.ring.write32(d + 12, if write { DESC_WRITE } else { 0 });
    }

    // Puts descriptor i on the driver ring; the device sees it at notify.
    fn offer(&mut self, i: usize) -> Result<(), MtStatus> {
        let slot = self.avail as usize % Q;
        let at = AVAIL + 4 + 2 * (slot & !1);
        let w = self.ring.read32(at);
        let w = if slot & 1 == 0 { w & 0xFFFF_0000 | i as u32 } else { w & 0xFFFF | (i as u32) << 16 };
        self.ring.write32(at, w);
        self.ring.sync_to_device(0, 4096)?;
        self.avail = self.avail.wrapping_add(1);
        self.ring.write32(AVAIL, (self.avail as u32) << 16);
        self.ring.sync_to_device(AVAIL, 4)
    }

    // The next descriptor the device is done with, and its length.
    fn take(&mut self) -> Result<Option<(usize, usize)>, MtStatus> {
        self.ring.sync_from_device(USED, 4 + 8 * Q)?;
        if (self.ring.read32(USED) >> 16) as u16 == self.used {
            return Ok(None);
        }
        let e = USED + 4 + 8 * (self.used as usize % Q);
        self.used = self.used.wrapping_add(1);
        Ok(Some((self.ring.read32(e) as usize % Q, self.ring.read32(e + 4) as usize)))
    }
}

struct Vnet {
    m: Mmio,
    mac: [u8; 6],
    rx: Queue,
    tx: Queue,
}

fn now_ms() -> u64 {
    sdk_std::time().map_or(0, |t| t.0 / 1_000_000)
}

impl Vnet {
    fn open(dev: &Device) -> Result<Vnet, MtStatus> {
        let &(pa, len) = dev.reg.first().ok_or(MTOS_ERR_NOT_FOUND)?;
        let m = Mmio::map(pa, len as usize)?;
        if m.read32(MAGIC) != VIRT || m.read32(DEVICE_ID) != NET {
            return Err(MTOS_ERR_NOT_FOUND);
        }
        if m.read32(VERSION) != 2 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        m.write32(STATUS, 0);
        m.write32(STATUS, ACK | DRIVER);
        m.write32(DEV_FEAT_SEL, 0);
        let f0 = m.read32(DEV_FEAT);
        m.write32(DEV_FEAT_SEL, 1);
        if m.read32(DEV_FEAT) & F_VERSION_1 == 0 || f0 & F_MAC == 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        m.write32(DRV_FEAT_SEL, 0);
        m.write32(DRV_FEAT, F_MAC);
        m.write32(DRV_FEAT_SEL, 1);
        m.write32(DRV_FEAT, F_VERSION_1);
        m.write32(STATUS, ACK | DRIVER | FEATURES_OK);
        if m.read32(STATUS) & FEATURES_OK == 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = m.read8(CONFIG + i);
        }
        let mut v = Vnet { m, mac, rx: Queue::new()?, tx: Queue::new()? };
        v.queue(RX)?;
        v.queue(TX)?;
        for i in 0..Q {
            v.rx.desc(i, BUF, true);
            v.rx.offer(i)?;
        }
        v.m.write32(STATUS, ACK | DRIVER | FEATURES_OK | DRIVER_OK);
        v.m.write32(QUEUE_NOTIFY, RX);
        Ok(v)
    }

    fn queue(&self, q: u32) -> Result<(), MtStatus> {
        let r = if q == RX { &self.rx.ring } else { &self.tx.ring };
        self.m.write32(QUEUE_SEL, q);
        if (self.m.read32(QUEUE_NUM_MAX) as usize) < Q {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        self.m.write32(QUEUE_NUM, Q as u32);
        for (reg, off) in [(QUEUE_DESC, 0), (QUEUE_AVAIL, AVAIL), (QUEUE_USED, USED)] {
            let pa = r.phys() + off as u64;
            self.m.write32(reg, pa as u32);
            self.m.write32(reg + 4, (pa >> 32) as u32);
        }
        self.m.write32(QUEUE_READY, 1);
        Ok(())
    }
}

impl Nic for Vnet {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn recv(&mut self, out: &mut [u8]) -> Result<usize, MtStatus> {
        let end = now_ms() + RECV_MS;
        loop {
            if let Some((i, len)) = self.rx.take()? {
                let n = len.saturating_sub(HDR).min(out.len()).min(MTU);
                self.rx.bufs.sync_from_device(i * BUF, BUF)?;
                self.rx.bufs.read(i * BUF + HDR, &mut out[..n]);
                self.rx.offer(i)?;
                self.m.write32(QUEUE_NOTIFY, RX);
                return Ok(n);
            }
            if now_ms() >= end {
                return Err(MTOS_ERR_TIMEOUT);
            }
            sdk_std::sleep(1_000_000);
        }
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), MtStatus> {
        let i = self.tx.avail as usize % Q;
        self.tx.bufs.write(i * BUF, &[0; HDR]);
        self.tx.bufs.write(i * BUF + HDR, frame);
        self.tx.bufs.sync_to_device(i * BUF, HDR + frame.len())?;
        self.tx.desc(i, HDR + frame.len(), false);
        self.tx.offer(i)?;
        self.m.write32(QUEUE_NOTIFY, TX);
        let end = now_ms() + SEND_MS;
        while self.tx.take()?.is_none() {
            if now_ms() >= end {
                return Err(MTOS_ERR_IO);
            }
        }
        Ok(())
    }
}

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-vnet: bad arguments: error {e}");
            return 1;
        }
    };
    let mut v = match Vnet::open(&dev) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("udrv-vnet: {}: error {e}", dev.srv);
            return 1;
        }
    };
    let m = v.mac;
    println!("udrv-vnet: {}: {:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", dev.srv, m[0], m[1], m[2], m[3], m[4], m[5]);
    match ether::serve(&dev.srv, &mut v) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-vnet: {}: error {e}", dev.srv);
            1
        }
    }
}
