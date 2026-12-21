// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An xHCI controller on PCI: one command ring, one event ring, polled.
//! Rings, contexts and buffers are DMA pages, synced at every hand-over
//! for platforms whose DMA does not snoop the caches. One transfer at a
//! time (the sdk serializes requests), but for interrupt IN transfers,
//! which stay queued until they complete.

use alloc::vec::Vec;
use core::ptr::{self, read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

use base_abi::{
    MTOS_ERR_BROKEN_PIPE, MTOS_ERR_BUSY, MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT,
    MTOS_ERR_UNSUPPORTED, MtStatus,
};
use sdk_kdrv::{Host, PciAddr};

/// The most one transfer moves: the size of the bounce buffer, aligned
/// so that no TRB crosses a 64 KiB boundary.
pub const CHUNK: usize = 64 * 1024;

// Port speeds, as PORTSC and the slot context give them.
pub const FULL: u8 = 1;
pub const LOW: u8 = 2;
pub const HIGH: u8 = 3;
pub const SUPER: u8 = 4;

const PAGE: usize = 4096;
// TRBs in a ring page; a transfer or command ring's last is a link back.
const TRBS: usize = PAGE / 16;
// Device slots turned on, at most.
const SLOTS: u32 = 32;

// Serial bus controller, USB, xHCI.
const CLASS: u32 = 0x0C_03_30;

// Capability registers.
const CAPLENGTH: usize = 0x00;
const HCSPARAMS1: usize = 0x04;
const HCSPARAMS2: usize = 0x08;
const HCCPARAMS1: usize = 0x10;
const DBOFF: usize = 0x14;
const RTSOFF: usize = 0x18;
const CAP_LEN: usize = 0x20;
// Operational registers, CAPLENGTH on.
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;
const CONFIG: usize = 0x38;
const PORTSC: usize = 0x400;
// Interrupter 0's, RTSOFF on.
const ERSTSZ: usize = 0x28;
const ERSTBA: usize = 0x30;
const ERDP: usize = 0x38;
const IR0_END: usize = 0x40;

const RUN: u32 = 1;
const HCRST: u32 = 1 << 1;
const HCH: u32 = 1;
const CNR: u32 = 1 << 11;
const AC64: u32 = 1;
const CSZ: u32 = 1 << 2;
const EHB: u64 = 1 << 3;

const CCS: u32 = 1;
const PED: u32 = 1 << 1;
const PR: u32 = 1 << 4;
const PP: u32 = 1 << 9;
const PRC: u32 = 1 << 21;
// The write-1-to-clear change bits.
const CHANGES: u32 = 0x7F << 17;

// TRB types.
const NORMAL: u32 = 1;
const SETUP: u32 = 2;
const DATA: u32 = 3;
const STATUS: u32 = 4;
const LINK: u32 = 6;
const ENABLE_SLOT: u32 = 9;
const DISABLE_SLOT: u32 = 10;
const ADDRESS_DEVICE: u32 = 11;
const CONFIGURE_ENDPOINT: u32 = 12;
const EVALUATE_CONTEXT: u32 = 13;
const RESET_ENDPOINT: u32 = 14;
const STOP_ENDPOINT: u32 = 15;
const SET_TR_DEQUEUE: u32 = 16;
const TRANSFER_EVENT: u32 = 32;
const COMMAND_EVENT: u32 = 33;

// TRB flags.
const CYCLE: u32 = 1;
const TC: u32 = 1 << 1;
const ISP: u32 = 1 << 2;
const CH: u32 = 1 << 4;
const IOC: u32 = 1 << 5;
const IDT: u32 = 1 << 6;
const DIR_IN: u32 = 1 << 16;

// Completion codes.
const SUCCESS: u32 = 1;
const STALL: u32 = 6;
const SHORT: u32 = 13;

// Endpoint types; an IN one adds 4.
const BULK: u8 = 2;
const INTERRUPT: u8 = 3;
const CONTROL: u32 = 4;

const START_MS: u64 = 1000;
const CMD_MS: u64 = 5000;
const XFER_MS: u64 = 5000;
const PORT_MS: u64 = 500;
// How long an interrupt IN read waits before MTOS_ERR_TIMEOUT.
const INTR_MS: u64 = 20;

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

/// # Safety
/// As rd, for all of v.
unsafe fn put(base: *mut u8, off: usize, v: &[u32]) {
    for (i, w) in v.iter().enumerate() {
        // SAFETY: the caller's contract.
        unsafe { wr(base, off + 4 * i, *w) };
    }
}

fn code(t: &[u32; 4]) -> u32 {
    t[2] >> 24
}

fn residual(t: &[u32; 4]) -> usize {
    (t[2] & 0xFF_FFFF) as usize
}

/// Where a device is: its root port, route string and tier (0 on a root
/// port), speed, and the hub slot and port of its transaction translator
/// (0, 0 for none).
#[derive(Clone, Copy)]
pub struct At {
    pub port: u8,
    pub route: u32,
    pub depth: u8,
    pub speed: u8,
    pub tt: (u8, u8),
}

/// An endpoint descriptor's fields, and the burst from its SuperSpeed
/// companion.
pub struct EpDesc {
    pub addr: u8,
    pub attrs: u8,
    pub mps: u16,
    pub interval: u8,
    pub burst: u8,
}

// A transfer or command ring: one page, the last TRB a link back.
struct Ring {
    pa: u64,
    va: *mut u8,
    enq: usize,
    cycle: u32,
}

impl Ring {
    // Queues t and returns its address.
    fn push(&mut self, t: [u32; 4]) -> u64 {
        let at = 16 * self.enq;
        // SAFETY: va is a ring page of ours and at a TRB in it; the cycle
        // bit goes last so the controller never sees half a TRB.
        unsafe {
            put(self.va, at, &t[..3]);
            fence(Ordering::Release);
            wr(self.va, at + 12, t[3] | self.cycle);
        }
        self.enq += 1;
        if self.enq == TRBS - 1 {
            // A link inside a TD chains like the TRB before it.
            let l = LINK << 10 | TC | t[3] & CH | self.cycle;
            // SAFETY: as above, the page's last TRB.
            unsafe {
                put(self.va, 16 * self.enq, &[self.pa as u32, (self.pa >> 32) as u32, 0]);
                fence(Ordering::Release);
                wr(self.va, 16 * self.enq + 12, l);
            }
            self.enq = 0;
            self.cycle ^= 1;
        }
        self.pa + at as u64
    }

    // Where the next TRB goes, with its cycle: a dequeue pointer.
    fn next(&self) -> u64 {
        (self.pa + 16 * self.enq as u64) | self.cycle as u64
    }
}

pub struct Ep {
    pub addr: u8,
    interrupt: bool,
    dci: u8,
    ring: Ring,
    // Interrupt IN: the buffer its transfers land in, their length, the
    // one queued and its event once that came.
    buf: (u64, *mut u8),
    len: usize,
    queued: Option<u64>,
    done: Option<[u32; 4]>,
}

pub struct Dev {
    pub slot: u8,
    pub at: At,
    /// The device descriptor, then its configuration's.
    pub desc: Vec<u8>,
    pub eps: Vec<Ep>,
    input: (u64, *mut u8),
    ep0: Ring,
}

pub struct Xhci {
    host: Host,
    mmio: *mut u8,
    len: usize,
    op: usize,
    rt: usize,
    db: usize,
    ports: u8,
    slots: u32,
    csz: usize,
    max_phys: u64,
    // Every DMA block, freed together once the controller is halted.
    dma: Vec<(u64, *mut u8, usize)>,
    dcbaa: *mut u8,
    cmd: Ring,
    ev: (u64, *mut u8),
    ev_at: usize,
    ev_cycle: u32,
    buf: (u64, *mut u8),
    // A command timed out: the controller may be gone.
    broken: bool,
    pub devs: Vec<Dev>,
}

// SAFETY: the pointers are the driver's own MMIO and DMA, touched only
// under the sdk's lock.
unsafe impl Send for Xhci {}

fn bar0(h: &Host, a: PciAddr) -> Result<u64, MtStatus> {
    let lo = h.pci_read_cfg(a, 0x10, 4)?;
    if lo & 1 != 0 {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    let mut pa = (lo & !0xF) as u64;
    if (lo >> 1) & 3 == 2 {
        pa |= (h.pci_read_cfg(a, 0x14, 4)? as u64) << 32;
    }
    Ok(pa)
}

fn portsc(p: u8) -> usize {
    PORTSC + 16 * (p as usize - 1)
}

// An endpoint context: type, max packet size, burst, interval, ring and
// max payload per service interval (interrupt endpoints).
fn ep_ctx(ty: u32, mps: u32, burst: u32, interval: u32, r: &Ring, esit: u32) -> [u32; 5] {
    let deq = r.next();
    let avg = match (ty, esit) {
        (CONTROL, _) => 8,
        (_, 0) => 3072,
        _ => esit,
    };
    [interval << 16, 3 << 1 | ty << 3 | burst << 8 | mps << 16, deq as u32, (deq >> 32) as u32, avg | esit << 16]
}

impl Xhci {
    /// Finds the first xHCI controller on PCI, resets it and starts it.
    pub fn open(h: Host) -> Result<Xhci, MtStatus> {
        let a = h.pci_find(CLASS, 0xFF_FF_FF, 0)?;
        // Memory space, bus mastering, and INTx off: it is polled.
        let cmd = h.pci_read_cfg(a, 4, 2)?;
        h.pci_write_cfg(a, 4, 2, cmd | 0x406)?;
        let pa = bar0(&h, a)?;
        // The registers' extent is in the first of them.
        let cap = h.map_mmio(pa, CAP_LEN)?;
        let r = [CAPLENGTH, HCSPARAMS1, HCSPARAMS2, HCCPARAMS1, DBOFF, RTSOFF].map(|o| {
            // SAFETY: cap maps CAP_LEN bytes of capability registers.
            unsafe { rd::<u32>(cap, o) }
        });
        h.unmap_mmio(cap, CAP_LEN)?;
        let (op, db, rt) = ((r[0] & 0xFF) as usize, (r[4] & !3) as usize, (r[5] & !0x1F) as usize);
        let (ports, slots) = ((r[1] >> 24) as u8, (r[1] & 0xFF).min(SLOTS));
        let len = (op + PORTSC + 16 * ports as usize).max(rt + IR0_END).max(db + 4 * (slots as usize + 1));
        let mut x = Xhci {
            host: h,
            mmio: ptr::null_mut(),
            len,
            op,
            rt,
            db,
            ports,
            slots,
            csz: if r[3] & CSZ != 0 { 64 } else { 32 },
            max_phys: if r[3] & AC64 != 0 { u64::MAX } else { 1 << 32 },
            dma: Vec::new(),
            dcbaa: ptr::null_mut(),
            cmd: Ring { pa: 0, va: ptr::null_mut(), enq: 0, cycle: 1 },
            ev: (0, ptr::null_mut()),
            ev_at: 0,
            ev_cycle: 1,
            buf: (0, ptr::null_mut()),
            broken: false,
            devs: Vec::new(),
        };
        // On error x's Drop gives back whatever was set up so far.
        x.mmio = h.map_mmio(pa, len)?;
        x.start(r[2])?;
        Ok(x)
    }

    pub fn host(&self) -> Host {
        self.host
    }

    pub fn ports(&self) -> u8 {
        self.ports
    }

    pub fn dev(&self, slot: u8) -> Option<&Dev> {
        self.devs.iter().find(|d| d.slot == slot)
    }

    fn idx(&self, slot: u8) -> Result<usize, MtStatus> {
        self.devs.iter().position(|d| d.slot == slot).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn op_rd(&self, off: usize) -> u32 {
        // SAFETY: mmio maps len bytes, which cover the operational
        // registers up to the last port's.
        unsafe { rd(self.mmio, self.op + off) }
    }

    fn op_wr(&self, off: usize, v: u32) {
        // SAFETY: as op_rd.
        unsafe { wr(self.mmio, self.op + off, v) }
    }

    fn op_wr64(&self, off: usize, v: u64) {
        self.op_wr(off, v as u32);
        self.op_wr(off + 4, (v >> 32) as u32);
    }

    fn rt_wr64(&self, off: usize, v: u64) {
        // SAFETY: mmio covers interrupter 0's registers, IR0_END on from rt.
        unsafe {
            wr(self.mmio, self.rt + off, v as u32);
            wr(self.mmio, self.rt + off + 4, (v >> 32) as u32);
        }
    }

    fn doorbell(&self, slot: u8, target: u32) {
        // TRBs and contexts reach memory before the controller looks.
        fence(Ordering::SeqCst);
        // SAFETY: mmio covers the doorbells of every enabled slot.
        unsafe { wr(self.mmio, self.db + 4 * slot as usize, target) }
    }

    // Writes the CPU's view of a DMA block back for the controller.
    fn clean(&self, va: *mut u8, len: usize) {
        let _ = self.host.dma_sync(va, len, true);
    }

    // Drops the CPU's view of a DMA block the controller wrote.
    fn inval(&self, va: *mut u8, len: usize) {
        let _ = self.host.dma_sync(va, len, false);
    }

    fn until(&self, ms: u64, done: impl Fn() -> bool) -> Result<(), MtStatus> {
        let end = self.host.time().0 + ms * 1_000_000;
        while !done() {
            if self.host.time().0 > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
            self.host.yield_now();
        }
        Ok(())
    }

    // Zeroed DMA memory the controller can reach (a reused ring page must
    // hold no stale TRBs), written back so no dirty line lands on what the
    // controller writes later.
    fn alloc(&mut self, len: usize, align: usize) -> Result<(u64, *mut u8), MtStatus> {
        let (pa, va) = self.host.alloc_dma(len, align, self.max_phys)?;
        self.dma.push((pa, va, len));
        // SAFETY: the block is ours, len long.
        unsafe { ptr::write_bytes(va, 0, len) };
        self.clean(va, len);
        Ok((pa, va))
    }

    fn page(&mut self) -> Result<(u64, *mut u8), MtStatus> {
        self.alloc(PAGE, PAGE)
    }

    fn ring(&mut self) -> Result<Ring, MtStatus> {
        let (pa, va) = self.page()?;
        Ok(Ring { pa, va, enq: 0, cycle: 1 })
    }

    // Reset, then the device context array (with scratchpads), the
    // command ring and the event ring, then run.
    fn start(&mut self, hcs2: u32) -> Result<(), MtStatus> {
        self.until(START_MS, || self.op_rd(USBSTS) & CNR == 0)?;
        self.op_wr(USBCMD, self.op_rd(USBCMD) & !RUN);
        self.until(START_MS, || self.op_rd(USBSTS) & HCH != 0)?;
        self.op_wr(USBCMD, HCRST);
        self.until(START_MS, || self.op_rd(USBCMD) & HCRST == 0 && self.op_rd(USBSTS) & CNR == 0)?;
        self.op_wr(CONFIG, self.slots);

        let (dcbaa, dva) = self.page()?;
        let n = (hcs2 >> 27 & 0x1F | (hcs2 >> 21 & 0x1F) << 5) as usize;
        if n > 0 {
            let (arr, ava) = self.alloc(8 * n, PAGE)?;
            for i in 0..n {
                let (p, _) = self.page()?;
                // SAFETY: ava is ours, 8 * n bytes long.
                unsafe { wr(ava, 8 * i, p) };
            }
            // SAFETY: dva is the DCBAA page; entry 0 is the scratchpads'.
            unsafe { wr(dva, 0, arr) };
            self.clean(ava, 8 * n);
        }
        self.clean(dva, PAGE);
        self.dcbaa = dva;
        self.op_wr64(DCBAAP, dcbaa);

        self.cmd = self.ring()?;
        self.op_wr64(CRCR, self.cmd.pa | 1);

        let (ev, eva) = self.page()?;
        let (erst, ersta) = self.alloc(16, 64)?;
        // SAFETY: ersta is ours, 16 bytes: the one segment's entry.
        unsafe {
            wr(ersta, 0, ev);
            wr(ersta, 8, TRBS as u32);
        }
        self.clean(ersta, 16);
        self.ev = (ev, eva);
        // SAFETY: as rt_wr64.
        unsafe { wr(self.mmio, self.rt + ERSTSZ, 1u32) };
        self.rt_wr64(ERDP, ev);
        self.rt_wr64(ERSTBA, erst);

        self.buf = self.alloc(CHUNK, CHUNK)?;
        self.op_wr(USBCMD, RUN);
        self.until(START_MS, || self.op_rd(USBSTS) & HCH == 0)?;
        // Power the ports where it is switched, and let links come up.
        for p in 1..=self.ports {
            self.op_wr(portsc(p), PP);
        }
        self.host.sleep_ms(200);
        Ok(())
    }

    /// Resets root port p if a device is there; returns its speed if the
    /// port is then enabled.
    pub fn reset_port(&mut self, p: u8) -> Result<Option<u8>, MtStatus> {
        if p == 0 || p > self.ports {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let r = portsc(p);
        if self.op_rd(r) & CCS == 0 {
            return Ok(None);
        }
        self.op_wr(r, PP | PR);
        self.until(PORT_MS, || self.op_rd(r) & PRC != 0)?;
        let s = self.op_rd(r);
        self.op_wr(r, PP | s & CHANGES);
        if s & PED == 0 {
            return Ok(None);
        }
        self.host.sleep_ms(10);
        Ok(Some((s >> 10 & 0xF) as u8))
    }

    // The next event, if the controller has written one.
    fn event(&mut self) -> Option<[u32; 4]> {
        let (pa, va) = self.ev;
        let at = 16 * self.ev_at;
        // SAFETY: va is the event ring page and at a TRB in it.
        let t = unsafe {
            self.inval(va.add(at), 16);
            if rd::<u32>(va, at + 12) & CYCLE != self.ev_cycle {
                return None;
            }
            fence(Ordering::Acquire);
            [rd(va, at), rd(va, at + 4), rd(va, at + 8), rd(va, at + 12)]
        };
        self.ev_at += 1;
        if self.ev_at == TRBS {
            self.ev_at = 0;
            self.ev_cycle ^= 1;
        }
        self.rt_wr64(ERDP, (pa + 16 * self.ev_at as u64) | EHB);
        Some(t)
    }

    // Takes events until one for a TRB in trbs. One for a queued
    // interrupt transfer is kept with it; the rest are dropped.
    fn wait(&mut self, trbs: &[u64], ms: u64) -> Result<[u32; 4], MtStatus> {
        let end = self.host.time().0 + ms * 1_000_000;
        loop {
            while let Some(t) = self.event() {
                let ty = t[3] >> 10 & 0x3F;
                if ty != TRANSFER_EVENT && ty != COMMAND_EVENT {
                    continue;
                }
                let trb = t[0] as u64 | (t[1] as u64) << 32;
                if trbs.contains(&trb) {
                    return Ok(t);
                }
                for e in self.devs.iter_mut().flat_map(|d| d.eps.iter_mut()) {
                    if e.queued == Some(trb) {
                        e.done = Some(t);
                    }
                }
            }
            if self.host.time().0 > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
            self.host.yield_now();
        }
    }

    fn command(&mut self, t: [u32; 4]) -> Result<[u32; 4], MtStatus> {
        if self.broken {
            return Err(MTOS_ERR_IO);
        }
        let trb = self.cmd.push(t);
        self.clean(self.cmd.va, PAGE);
        self.doorbell(0, 0);
        match self.wait(&[trb], CMD_MS) {
            Ok(e) if code(&e) == SUCCESS => Ok(e),
            Ok(_) => Err(MTOS_ERR_IO),
            Err(e) => {
                self.broken = true;
                Err(e)
            }
        }
    }

    // The slot context for dev d with entries endpoint contexts; a hub's
    // gives its port count and TT think time.
    fn slot_ctx(&self, d: usize, entries: u32, hub: Option<(u8, u8)>) -> [u32; 4] {
        let a = self.devs[d].at;
        let (flag, n, think) = match hub {
            Some((n, t)) => (1 << 26, (n as u32) << 24, (t as u32) << 16),
            None => (0, 0, 0),
        };
        [
            a.route | (a.speed as u32) << 20 | flag | entries << 27,
            (a.port as u32) << 16 | n,
            a.tt.0 as u32 | (a.tt.1 as u32) << 8 | think,
            0,
        ]
    }

    // Hands dev d's input context to command cmd: the slot context and
    // endpoint contexts by DCI, each added.
    fn input(&mut self, d: usize, cmd: u32, slot: [u32; 4], eps: &[(u8, [u32; 5])]) -> Result<(), MtStatus> {
        let (pa, va) = self.devs[d].input;
        let add = eps.iter().fold(1u32, |a, (dci, _)| a | 1 << dci);
        // SAFETY: va is dev d's input context page; 33 contexts of at most
        // 64 bytes fit in it.
        unsafe {
            ptr::write_bytes(va, 0, PAGE);
            put(va, 4, &[add]);
            put(va, self.csz, &slot);
            for (dci, c) in eps {
                put(va, (*dci as usize + 1) * self.csz, c);
            }
        }
        self.clean(va, PAGE);
        let s = self.devs[d].slot as u32;
        self.command([pa as u32, (pa >> 32) as u32, 0, cmd << 10 | s << 24]).map(|_| ())
    }

    /// Gives a slot to the device at at and addresses it, ep0 sized.
    pub fn address(&mut self, at: At) -> Result<u8, MtStatus> {
        if self.devs.len() >= self.slots as usize {
            return Err(MTOS_ERR_BUSY);
        }
        let (out, input, ep0) = (self.page()?, self.page()?, self.ring()?);
        let slot = (self.command([0, 0, 0, ENABLE_SLOT << 10])?[3] >> 24) as u8;
        if slot == 0 || slot as u32 > self.slots {
            return Err(MTOS_ERR_IO);
        }
        // SAFETY: dcbaa is the DCBAA page, slots + 1 entries used.
        unsafe { wr(self.dcbaa, 8 * slot as usize, out.0) };
        self.clean(self.dcbaa, PAGE);
        self.devs.push(Dev { slot, at, desc: Vec::new(), eps: Vec::new(), input, ep0 });
        if let Err(e) = self.address_slot(slot) {
            self.forget(slot);
            return Err(e);
        }
        Ok(slot)
    }

    fn address_slot(&mut self, slot: u8) -> Result<(), MtStatus> {
        let d = self.idx(slot)?;
        let speed = self.devs[d].at.speed;
        let mps = match speed {
            LOW | FULL => 8,
            HIGH => 64,
            _ => 512,
        };
        let c = ep_ctx(CONTROL, mps, 0, 0, &self.devs[d].ep0, 0);
        self.input(d, ADDRESS_DEVICE, self.slot_ctx(d, 1, None), &[(1, c)])?;
        if speed != FULL {
            return Ok(());
        }
        // A full-speed device's ep0 packets may be 8 to 64 bytes: it says.
        let mut b = [0u8; 8];
        if self.control(slot, [0x80, 6, 0, 1, 0, 0, 8, 0], &mut b)? < 8 {
            return Err(MTOS_ERR_IO);
        }
        if b[7] == 8 {
            return Ok(());
        }
        let c = ep_ctx(CONTROL, b[7] as u32, 0, 0, &self.devs[d].ep0, 0);
        self.input(d, EVALUATE_CONTEXT, self.slot_ctx(d, 1, None), &[(1, c)])
    }

    /// Sets up slot's bulk and interrupt endpoints among eps; hub, for a
    /// hub, is its port count and TT think time.
    pub fn configure(&mut self, slot: u8, eps: &[EpDesc], hub: Option<(u8, u8)>) -> Result<(), MtStatus> {
        let d = self.idx(slot)?;
        let speed = self.devs[d].at.speed;
        let mut ctxs: Vec<(u8, [u32; 5])> = Vec::new();
        let mut v = Vec::new();
        for e in eps {
            let kind = e.attrs & 3;
            let input = e.addr & 0x80 != 0;
            let dci = 2 * (e.addr & 0xF) + input as u8;
            if (kind != BULK && kind != INTERRUPT) || dci < 2 || ctxs.iter().any(|c| c.0 == dci) {
                continue;
            }
            let ring = self.ring()?;
            let mps = (e.mps & 0x7FF) as u32;
            let (interval, burst, esit) = match kind {
                INTERRUPT if speed >= HIGH => {
                    // High speed puts extra transactions in wMaxPacketSize.
                    let b = if speed == HIGH { (e.mps >> 11 & 3) as u32 } else { e.burst as u32 };
                    (e.interval.clamp(1, 16) as u32 - 1, b, mps * (b + 1))
                }
                // Frames, as a power of two of 125 µs.
                INTERRUPT => ((e.interval.max(1) as u32 * 8).ilog2().clamp(3, 10), 0, mps),
                _ => (0, e.burst as u32, 0),
            };
            let ty = kind as u32 + if input { 4 } else { 0 };
            ctxs.push((dci, ep_ctx(ty, mps, burst, interval, &ring, esit)));
            let (buf, len) = match kind == INTERRUPT && input {
                true => (self.page()?, (esit as usize).min(PAGE)),
                false => ((0, ptr::null_mut()), 0),
            };
            v.push(Ep { addr: e.addr, interrupt: kind == INTERRUPT, dci, ring, buf, len, queued: None, done: None });
        }
        let entries = ctxs.iter().map(|c| c.0 as u32).max().unwrap_or(1);
        self.input(d, CONFIGURE_ENDPOINT, self.slot_ctx(d, entries, hub), &ctxs)?;
        self.devs[d].eps = v;
        Ok(())
    }

    /// Gives up on slot: the controller forgets the device.
    pub fn forget(&mut self, slot: u8) {
        let Ok(d) = self.idx(slot) else {
            return;
        };
        let _ = self.command([0, 0, 0, DISABLE_SLOT << 10 | (slot as u32) << 24]);
        // SAFETY: as in address.
        unsafe { wr(self.dcbaa, 8 * slot as usize, 0u64) };
        self.clean(self.dcbaa, PAGE);
        self.devs.remove(d);
    }

    fn ep_ring(&mut self, d: usize, dci: u8) -> Option<&mut Ring> {
        let dev = &mut self.devs[d];
        if dci == 1 {
            return Some(&mut dev.ep0);
        }
        dev.eps.iter_mut().find(|e| e.dci == dci).map(|e| &mut e.ring)
    }

    // Stops (or, halted, resets) an endpoint and moves its dequeue
    // pointer past everything queued.
    fn skip(&mut self, d: usize, dci: u8, how: u32) -> Result<(), MtStatus> {
        let s = (self.devs[d].slot as u32) << 24 | (dci as u32) << 16;
        self.command([0, 0, 0, how << 10 | s])?;
        let deq = self.ep_ring(d, dci).ok_or(MTOS_ERR_NOT_FOUND)?.next();
        self.command([deq as u32, (deq >> 32) as u32, 0, SET_TR_DEQUEUE << 10 | s])?;
        for e in self.devs[d].eps.iter_mut().filter(|e| e.dci == dci) {
            e.queued = None;
            e.done = None;
        }
        Ok(())
    }

    // A transfer's outcome: a failed one has halted its endpoint and a
    // late one is still queued, so either way the ring is moved past it.
    fn check(&mut self, d: usize, dci: u8, r: Result<[u32; 4], MtStatus>) -> Result<[u32; 4], MtStatus> {
        let (how, err) = match r {
            Ok(t) if matches!(code(&t), SUCCESS | SHORT) => return Ok(t),
            Ok(t) if code(&t) == STALL => (RESET_ENDPOINT, MTOS_ERR_BROKEN_PIPE),
            Ok(_) => (RESET_ENDPOINT, MTOS_ERR_IO),
            Err(e) => (STOP_ENDPOINT, e),
        };
        let _ = self.skip(d, dci, how);
        Err(err)
    }

    /// One control transfer on slot's ep0: setup, then its wLength bytes
    /// into or out of data. Returns the bytes moved.
    pub fn control(&mut self, slot: u8, setup: [u8; 8], data: &mut [u8]) -> Result<usize, MtStatus> {
        if self.broken {
            return Err(MTOS_ERR_IO);
        }
        let d = self.idx(slot)?;
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        if len > data.len() || len > CHUNK {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let input = setup[0] & 0x80 != 0;
        let (pa, va) = self.buf;
        if !input {
            // SAFETY: va is the bounce buffer, CHUNK long; len is at most that.
            unsafe { ptr::copy_nonoverlapping(data.as_ptr(), va, len) };
        }
        self.clean(va, len.max(1));
        let trt = match (len, input) {
            (0, _) => 0,
            (_, false) => 2,
            (_, true) => 3,
        };
        let r = &mut self.devs[d].ep0;
        let s = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
        let s2 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
        r.push([s, s2, 8, SETUP << 10 | IDT | trt << 16]);
        let dir = if input { DIR_IN } else { 0 };
        // A short IN data stage has its own event, with the residue.
        let data_trb = (len > 0).then(|| r.push([pa as u32, (pa >> 32) as u32, len as u32, DATA << 10 | ISP | dir]));
        let status = r.push([0, 0, 0, STATUS << 10 | IOC | if input && len > 0 { 0 } else { DIR_IN }]);
        let rva = r.va;
        self.clean(rva, PAGE);
        self.doorbell(slot, 1);
        let mut n = len;
        loop {
            let r = self.wait(&[data_trb.unwrap_or(status), status], XFER_MS);
            let t = self.check(d, 1, r)?;
            if t[0] as u64 | (t[1] as u64) << 32 == status {
                break;
            }
            n = len - residual(&t).min(len);
        }
        if input {
            self.inval(va, len.max(1));
            // SAFETY: the controller is done with the bounce buffer.
            unsafe { ptr::copy_nonoverlapping(va, data.as_mut_ptr(), n) };
        }
        Ok(n)
    }

    // Queues a transfer of n bytes at pa on dev d's endpoint e.
    fn queue(&mut self, d: usize, e: usize, pa: u64, n: usize) -> u64 {
        let slot = self.devs[d].slot;
        let ep = &mut self.devs[d].eps[e];
        let trb = ep.ring.push([pa as u32, (pa >> 32) as u32, n as u32, NORMAL << 10 | ISP | IOC]);
        let (va, dci) = (ep.ring.va, ep.dci);
        self.clean(va, PAGE);
        self.doorbell(slot, dci as u32);
        trb
    }

    fn ep(&self, slot: u8, addr: u8) -> Result<(usize, usize), MtStatus> {
        let d = self.idx(slot)?;
        let e = self.devs[d].eps.iter().position(|e| e.addr == addr).ok_or(MTOS_ERR_NOT_FOUND)?;
        Ok((d, e))
    }

    // One transfer of n bytes through the bounce buffer; returns the bytes
    // moved.
    fn bounce(&mut self, d: usize, e: usize, n: usize) -> Result<usize, MtStatus> {
        if self.broken {
            return Err(MTOS_ERR_IO);
        }
        let pa = self.buf.0;
        let trb = self.queue(d, e, pa, n);
        let r = self.wait(&[trb], XFER_MS);
        let t = self.check(d, self.devs[d].eps[e].dci, r)?;
        Ok(n - residual(&t).min(n))
    }

    /// One transfer from IN endpoint addr of slot into out, at most CHUNK
    /// bytes; returns the bytes read.
    pub fn read(&mut self, slot: u8, addr: u8, out: &mut [u8]) -> Result<usize, MtStatus> {
        let (d, e) = self.ep(slot, addr)?;
        if addr & 0x80 == 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if self.devs[d].eps[e].interrupt {
            return self.interrupt_in(d, e, out);
        }
        let n = out.len().min(CHUNK);
        let va = self.buf.1;
        self.clean(va, n.max(1));
        let n = self.bounce(d, e, n)?;
        self.inval(va, n.max(1));
        // SAFETY: the controller is done with the bounce buffer.
        unsafe { ptr::copy_nonoverlapping(va, out.as_mut_ptr(), n) };
        Ok(n)
    }

    /// One transfer of data, at most CHUNK bytes of it, to OUT endpoint
    /// addr of slot; returns the bytes written.
    pub fn write(&mut self, slot: u8, addr: u8, data: &[u8]) -> Result<usize, MtStatus> {
        let (d, e) = self.ep(slot, addr)?;
        if addr & 0x80 != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let n = data.len().min(CHUNK);
        let va = self.buf.1;
        // SAFETY: va is the bounce buffer, CHUNK long.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), va, n) };
        self.clean(va, n.max(1));
        self.bounce(d, e, n)
    }

    // An interrupt IN transfer into the endpoint's own buffer, queued until
    // it completes: a read that finds nothing yet leaves it for the next.
    fn interrupt_in(&mut self, d: usize, e: usize, out: &mut [u8]) -> Result<usize, MtStatus> {
        if self.broken {
            return Err(MTOS_ERR_IO);
        }
        let ep = &self.devs[d].eps[e];
        let ((pa, va), len, dci) = (ep.buf, ep.len, ep.dci);
        let trb = match ep.queued {
            Some(t) => t,
            None => {
                self.clean(va, len);
                let t = self.queue(d, e, pa, len);
                self.devs[d].eps[e].queued = Some(t);
                t
            }
        };
        let t = match self.devs[d].eps[e].done.take() {
            Some(t) => t,
            None => self.wait(&[trb], INTR_MS)?,
        };
        self.devs[d].eps[e].queued = None;
        let t = self.check(d, dci, Ok(t))?;
        let n = (len - residual(&t).min(len)).min(out.len());
        self.inval(va, len);
        // SAFETY: the controller is done with the endpoint's buffer.
        unsafe { ptr::copy_nonoverlapping(va, out.as_mut_ptr(), n) };
        Ok(n)
    }
}

impl Drop for Xhci {
    // The controller is halted before its memory goes; one that will not
    // halt keeps its DMA, which the kernel then reports as leaked.
    fn drop(&mut self) {
        if self.mmio.is_null() {
            return;
        }
        self.op_wr(USBCMD, 0);
        if self.until(START_MS, || self.op_rd(USBSTS) & HCH != 0).is_ok() {
            let h = self.host;
            for (pa, va, len) in self.dma.drain(..) {
                let _ = h.dealloc_dma(pa, va, len);
            }
        }
        let _ = self.host.unmap_mmio(self.mmio, self.len);
    }
}
