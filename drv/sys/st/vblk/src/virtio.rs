// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A virtio 1.x block device over PCI (modern transport, one split
//! virtqueue). Polled, one request at a time: no IRQs yet, and the sdk
//! serializes requests anyway.

use core::ptr::{self, read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MtStatus};
use sdk_kdrv::{Host, PciAddr};

pub const SECTOR: usize = 512;
/// The most one request moves: the size of the bounce buffer.
pub const CHUNK: usize = 64 * 1024;

const VENDOR: u32 = 0x1AF4;
// Transitional and modern virtio-blk.
const DEVICES: [u32; 2] = [0x1001, 0x1042];
// Mass storage, SCSI: what virtio-blk-pci reports.
const CLASS: u32 = 0x01_00_00;
const CLASS_MASK: u32 = 0xFF_FF_00;

// Device status bits.
const ACKNOWLEDGE: u8 = 1;
const DRIVER: u8 = 2;
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;
// Feature bits: VIRTIO_BLK_F_RO in word 0, VIRTIO_F_VERSION_1 in word 1.
const F_RO: u32 = 1 << 5;
const F_VERSION_1: u32 = 1 << 0;

// virtio_pci_common_cfg.
const DEV_FEAT_SEL: usize = 0x00;
const DEV_FEAT: usize = 0x04;
const DRV_FEAT_SEL: usize = 0x08;
const DRV_FEAT: usize = 0x0C;
const STATUS: usize = 0x14;
const GENERATION: usize = 0x15;
const Q_SELECT: usize = 0x16;
const Q_SIZE: usize = 0x18;
const Q_ENABLE: usize = 0x1C;
const Q_NOTIFY_OFF: usize = 0x1E;
const Q_DESC: usize = 0x20;
const Q_DRIVER: usize = 0x28;
const Q_DEVICE: usize = 0x30;
const COMMON_LEN: usize = 0x38;

// The DMA block: the queue in its first page, then the request header,
// its status byte, and the data bounce buffer.
const QSIZE: u16 = 8;
const DESC: usize = 0x000;
const AVAIL: usize = 0x100;
const USED: usize = 0x200;
const HDR: usize = 0x400;
const ST: usize = 0x410;
const DATA: usize = 0x1000;
const DMA_LEN: usize = DATA + CHUNK;

const D_NEXT: u16 = 1;
const D_WRITE: u16 = 2;
const T_IN: u32 = 0;
const T_OUT: u32 = 1;

const TIMEOUT_NS: u64 = 5_000_000_000;

/// # Safety
/// base + off must lie in a mapping this driver owns, aligned for T.
unsafe fn rd<T: Copy>(base: *mut u8, off: usize) -> T {
    // SAFETY: the caller's contract.
    unsafe { read_volatile(base.add(off) as *const T) }
}

/// # Safety
/// As rd.
unsafe fn wr<T>(base: *mut u8, off: usize, v: T) {
    // SAFETY: the caller's contract.
    unsafe { write_volatile(base.add(off) as *mut T, v) }
}

pub struct Blk {
    host: Host,
    common: *mut u8,
    notify: *mut u8,
    device: *mut u8,
    maps: [(*mut u8, usize); 3],
    dma: (u64, *mut u8),
    avail: u16,
    used: u16,
    // A request timed out: the device may still own the buffers.
    broken: bool,
    pub sectors: u64,
    pub ro: bool,
}

// SAFETY: the pointers are the driver's own MMIO and DMA, touched only
// under the sdk's lock.
unsafe impl Send for Blk {}

// A capability's (bar, offset, length).
type Cap = (u32, u32, u32);

fn find(h: &Host) -> Result<PciAddr, MtStatus> {
    for i in 0.. {
        let a = h.pci_find(CLASS, CLASS_MASK, i)?;
        let id = h.pci_read_cfg(a, 0, 4)?;
        if id & 0xFFFF == VENDOR && DEVICES.contains(&(id >> 16)) {
            return Ok(a);
        }
    }
    Err(MTOS_ERR_NOT_FOUND)
}

fn bar(h: &Host, a: PciAddr, n: u32) -> Result<u64, MtStatus> {
    if n > 5 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let off = 0x10 + 4 * n as u16;
    let lo = h.pci_read_cfg(a, off, 4)?;
    if lo & 1 != 0 {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    let mut pa = (lo & !0xF) as u64;
    if (lo >> 1) & 3 == 2 && n < 5 {
        pa |= (h.pci_read_cfg(a, off + 4, 4)? as u64) << 32;
    }
    Ok(pa)
}

// The common, notify and device capabilities, and the notify multiplier.
fn caps(h: &Host, a: PciAddr) -> Result<(Cap, Cap, Cap, u32), MtStatus> {
    if h.pci_read_cfg(a, 6, 2)? & 0x10 == 0 {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    let (mut common, mut notify, mut device, mut mult) = (None, None, None, 0);
    let mut p = (h.pci_read_cfg(a, 0x34, 1)? & 0xFC) as u16;
    // A list longer than config space can hold is a loop.
    for _ in 0..48 {
        if p == 0 {
            break;
        }
        if h.pci_read_cfg(a, p, 1)? == 9 {
            let c = (h.pci_read_cfg(a, p + 4, 1)?, h.pci_read_cfg(a, p + 8, 4)?, h.pci_read_cfg(a, p + 12, 4)?);
            match h.pci_read_cfg(a, p + 3, 1)? {
                1 if common.is_none() => common = Some(c),
                2 if notify.is_none() => {
                    notify = Some(c);
                    mult = h.pci_read_cfg(a, p + 16, 4)?;
                }
                4 if device.is_none() => device = Some(c),
                _ => {}
            }
        }
        p = (h.pci_read_cfg(a, p + 1, 1)? & 0xFC) as u16;
    }
    match (common, notify, device) {
        (Some(c), Some(n), Some(d)) => Ok((c, n, d, mult)),
        _ => Err(MTOS_ERR_UNSUPPORTED),
    }
}

impl Blk {
    /// Finds the first virtio-blk on PCI and brings it up.
    pub fn open(h: Host) -> Result<Blk, MtStatus> {
        let a = find(&h)?;
        // Memory space, bus mastering, and INTx off: it is polled.
        let cmd = h.pci_read_cfg(a, 4, 2)?;
        h.pci_write_cfg(a, 4, 2, cmd | 0x406)?;
        let (c, n, d, mult) = caps(&h, a)?;
        if (c.2 as usize) < COMMON_LEN || d.2 < 8 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let mut b = Blk {
            host: h,
            common: ptr::null_mut(),
            notify: ptr::null_mut(),
            device: ptr::null_mut(),
            maps: [(ptr::null_mut(), 0); 3],
            dma: (0, ptr::null_mut()),
            avail: 0,
            used: 0,
            broken: false,
            sectors: 0,
            ro: false,
        };
        // On error b's Drop gives back whatever was set up so far.
        for (i, cap) in [c, n, d].iter().enumerate() {
            let va = h.map_mmio(bar(&h, a, cap.0)? + cap.1 as u64, cap.2 as usize)?;
            b.maps[i] = (va, cap.2 as usize);
        }
        b.common = b.maps[0].0;
        b.device = b.maps[2].0;
        b.dma = h.alloc_dma(DMA_LEN, 4096, u64::MAX)?;
        // SAFETY: the block is ours, DMA_LEN long.
        unsafe { ptr::write_bytes(b.dma.1, 0, DMA_LEN) };
        b.start(n, mult)?;
        Ok(b)
    }

    fn reset(&self) -> Result<(), MtStatus> {
        // SAFETY: common maps COMMON_LEN bytes of the common config.
        unsafe { wr::<u8>(self.common, STATUS, 0) };
        // SAFETY: as above.
        self.wait(|| unsafe { rd::<u8>(self.common, STATUS) } == 0)
    }

    // Device initialization (virtio 1.x §3.1.1) with queue 0.
    fn start(&mut self, n: Cap, mult: u32) -> Result<(), MtStatus> {
        let c = self.common;
        self.reset()?;
        // SAFETY: c maps the common config (open checked its length);
        // device at least 8 bytes of block config; the DMA block is ours.
        unsafe {
            wr::<u8>(c, STATUS, ACKNOWLEDGE | DRIVER);
            wr::<u32>(c, DEV_FEAT_SEL, 0);
            self.ro = rd::<u32>(c, DEV_FEAT) & F_RO != 0;
            wr::<u32>(c, DEV_FEAT_SEL, 1);
            if rd::<u32>(c, DEV_FEAT) & F_VERSION_1 == 0 {
                return Err(MTOS_ERR_UNSUPPORTED);
            }
            wr::<u32>(c, DRV_FEAT_SEL, 0);
            wr::<u32>(c, DRV_FEAT, 0);
            wr::<u32>(c, DRV_FEAT_SEL, 1);
            wr::<u32>(c, DRV_FEAT, F_VERSION_1);
            wr::<u8>(c, STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
            if rd::<u8>(c, STATUS) & FEATURES_OK == 0 {
                return Err(MTOS_ERR_UNSUPPORTED);
            }

            wr::<u16>(c, Q_SELECT, 0);
            if rd::<u16>(c, Q_SIZE) < QSIZE {
                return Err(MTOS_ERR_UNSUPPORTED);
            }
            wr::<u16>(c, Q_SIZE, QSIZE);
            let off = rd::<u16>(c, Q_NOTIFY_OFF) as u64 * mult as u64;
            if off + 2 > n.2 as u64 {
                return Err(MTOS_ERR_UNSUPPORTED);
            }
            self.notify = self.maps[1].0.add(off as usize);
            let pa = self.dma.0;
            for (reg, at) in [(Q_DESC, DESC), (Q_DRIVER, AVAIL), (Q_DEVICE, USED)] {
                let a = pa + at as u64;
                wr::<u32>(c, reg, a as u32);
                wr::<u32>(c, reg + 4, (a >> 32) as u32);
            }
            // VIRTQ_AVAIL_F_NO_INTERRUPT: it is polled.
            wr::<u16>(self.dma.1, AVAIL, 1);
            wr::<u16>(c, Q_ENABLE, 1);
            wr::<u8>(c, STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);

            // capacity, read whole: the generation changes if it moves.
            loop {
                let g = rd::<u8>(c, GENERATION);
                let lo = rd::<u32>(self.device, 0) as u64;
                let hi = rd::<u32>(self.device, 4) as u64;
                if rd::<u8>(c, GENERATION) == g {
                    self.sectors = hi << 32 | lo;
                    break;
                }
            }
        }
        Ok(())
    }

    fn wait(&self, done: impl Fn() -> bool) -> Result<(), MtStatus> {
        let end = self.host.time().0 + TIMEOUT_NS;
        while !done() {
            if self.host.time().0 > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
            self.host.yield_now();
        }
        Ok(())
    }

    /// The bounce buffer requests read into and write from.
    pub fn data(&mut self) -> &mut [u8] {
        // SAFETY: the buffer is ours and the device only touches it
        // inside io, which takes &mut self too.
        unsafe { core::slice::from_raw_parts_mut(self.dma.1.add(DATA), CHUNK) }
    }

    /// Moves len bytes (whole sectors, at most CHUNK) between sector and
    /// the bounce buffer.
    pub fn io(&mut self, write: bool, sector: u64, len: usize) -> Result<(), MtStatus> {
        if self.broken {
            return Err(MTOS_ERR_IO);
        }
        if len == 0 || len > CHUNK || len % SECTOR != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let (pa, m) = self.dma;
        let descs = [
            (pa + HDR as u64, 16, D_NEXT),
            (pa + DATA as u64, len as u32, D_NEXT | if write { 0 } else { D_WRITE }),
            (pa + ST as u64, 1, D_WRITE),
        ];
        // SAFETY: m is our DMA block and the device is idle: the last
        // request completed (or we are broken and returned above).
        unsafe {
            wr::<u32>(m, HDR, if write { T_OUT } else { T_IN });
            wr::<u32>(m, HDR + 4, 0);
            wr::<u64>(m, HDR + 8, sector);
            wr::<u8>(m, ST, 0xFF);
            for (i, (a, l, f)) in descs.iter().enumerate() {
                let d = DESC + 16 * i;
                wr::<u64>(m, d, *a);
                wr::<u32>(m, d + 8, *l);
                wr::<u16>(m, d + 12, *f);
                wr::<u16>(m, d + 14, i as u16 + 1);
            }
            wr::<u16>(m, AVAIL + 4 + 2 * (self.avail % QSIZE) as usize, 0);
            fence(Ordering::SeqCst);
            self.avail = self.avail.wrapping_add(1);
            wr::<u16>(m, AVAIL + 2, self.avail);
            fence(Ordering::SeqCst);
            wr::<u16>(self.notify, 0, 0);
        }
        let want = self.used.wrapping_add(1);
        // SAFETY: the used ring's idx is in our DMA block.
        if let Err(e) = self.wait(|| unsafe { rd::<u16>(m, USED + 2) } == want) {
            self.broken = true;
            return Err(e);
        }
        fence(Ordering::SeqCst);
        self.used = want;
        // SAFETY: the device has finished with the request.
        if unsafe { rd::<u8>(m, ST) } != 0 {
            return Err(MTOS_ERR_IO);
        }
        Ok(())
    }
}

impl Drop for Blk {
    // The device is stopped before its memory goes; one that will not
    // stop keeps its DMA, which the kernel then reports as leaked.
    fn drop(&mut self) {
        let stopped = self.common.is_null() || self.reset().is_ok();
        if stopped && !self.dma.1.is_null() {
            let _ = self.host.dealloc_dma(self.dma.0, self.dma.1, DMA_LEN);
        }
        for (va, len) in self.maps {
            if !va.is_null() {
                let _ = self.host.unmap_mmio(va, len);
            }
        }
    }
}
