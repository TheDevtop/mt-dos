// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ring 0 drivers (sys-*.sys): loading (9C), the HostApi they call, their
//! channels, the 5-step unload (mtoskrnl-design.md §7.3) and \dev\kdrv\.
//!
//! Driver code runs on the thread of whoever calls it, at Passive: on_msg
//! on the requester's, on_reply on the replier's. It may be entered by
//! several threads at once. Once a driver is dead (state DEAD) nothing
//! enters it again, and only then is its image unmapped.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod host;
mod image;
mod irq;
mod kdrv;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use base_abi::{
    MTOS_ERR_ABI_MISMATCH, MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUSY, MTOS_ERR_CANCELLED, MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG,
    MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNLOADING, MTOS_ERR_UNSUPPORTED, MTOS_OK, MtStatus, MT_KIND_SYS,
};
use base_kabi::{ByteSlice, DriverEntryFn, DriverVtable, KDRV_ABI_VERSION};
use base_proto::{ClientId, DEFAULT_MSIZE, HEADER_LEN, MAX_MSIZE, Msg, NO_TAG, PROTO_VERSION, ReqCtx, TFLUSH, TVERSION, encode};
use base_rtl::elf64::{self, DT_INIT_ARRAY, DT_NEEDED, Note, PT_INTERP, PT_TLS};
use mtoskrnl_hal_core::{Irql, SYS_BASE, SYS_SIZE, SpinLock, cpu};
use mtoskrnl_ke_ts::{self as ts, Mutex};
use mtoskrnl_msg::{self as msg, ChannelId, Endpoint, Reply, rerror};

use image::{Image, PAGE};

pub use irq::{IrqRouter, SLOTS as IRQ_SLOTS, interrupt};
pub use kdrv::endpoint as kdrv_endpoint;

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = elf64::EM_X86_64;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = elf64::EM_AARCH64;

/// A driver speaks as ClientId(DRIVER | id), apart from every process.
pub const DRIVER: u64 = 1 << 63;

// How long unload waits for a driver's requests to end once flushed.
const DRAIN_NS: u64 = 1_000_000_000;

/// \srv\ as drivers use it: mtoskrnl-sv-srv, wired in mtoskrnl-ex.
pub trait EndpointPublisher: Sync {
    fn publish(&self, name: &str, chan: ChannelId) -> Result<(), MtStatus>;
    fn lookup(&self, name: &str) -> Option<ChannelId>;
    fn delist(&self, name: &str);
}

const LOADING: u8 = 0;
const RUNNING: u8 = 1;
const UNLOADING: u8 = 2;
const DEAD: u8 = 3;
// Dead, but DMA buffers it never freed keep it mapped for good.
const LEAKED: u8 = 4;
const STATES: [&str; 5] = ["loading", "running", "unloading", "dead", "leaked"];

// The driver's DriverVtable, its pointers as plain values.
#[derive(Clone, Copy)]
struct Vt {
    ctx: usize,
    on_msg: extern "C" fn(*mut core::ffi::c_void, u64, u64, u16, ByteSlice),
    on_flush: extern "C" fn(*mut core::ffi::c_void, u64, u16),
    on_reply: extern "C" fn(*mut core::ffi::c_void, u64, u16, ByteSlice),
    on_unload: extern "C" fn(*mut core::ffi::c_void) -> u32,
    on_wake: extern "C" fn(*mut core::ffi::c_void),
}

impl Vt {
    fn ctx(&self) -> *mut core::ffi::c_void {
        self.ctx as *mut core::ffi::c_void
    }
}

/// What a driver holds, so unload can check and take it back.
#[derive(Default)]
struct Res {
    vt: Option<Vt>,
    // Replies to its own requests that came before it had a vtable.
    early: Vec<(u64, Vec<u8>)>,
    // ptr -> (size, align)
    pool: BTreeMap<usize, (usize, usize)>,
    // va -> len
    mmio: BTreeMap<usize, usize>,
    // phys -> (va, len)
    dma: BTreeMap<u64, (usize, usize)>,
    // Requests to it not yet answered: (channel, tag).
    inflight: BTreeSet<(u64, u16)>,
    // Its endpoints, published in \srv\, and the channels it is a client of.
    chans: Vec<(ChannelId, String)>,
    clients: Vec<ChannelId>,
    // Its interrupt slots.
    irqs: Vec<usize>,
}

pub struct Driver {
    pub id: u32,
    pub name: String,
    me: Weak<Driver>,
    ports: Vec<u16>,
    host: host::Host,
    state: AtomicU8,
    // Threads inside the driver's code.
    calls: AtomicU32,
    // It called wake: the worker runs its on_wake.
    wake: AtomicBool,
    // Rank 55 at Dispatch: a leaf, and HostApi may be called from a DPC.
    res: SpinLock<Res>,
}

impl Driver {
    pub fn client(&self) -> ClientId {
        ClientId(DRIVER | self.id as u64)
    }

    fn state(&self) -> u8 {
        self.state.load(Ordering::SeqCst)
    }

    pub fn state_name(&self) -> &'static str {
        STATES[self.state() as usize]
    }

    // Counted before the state is read: unload marks the driver dead,
    // then waits for calls to drain. Safe in interrupt context.
    fn enter(&self) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.state() < DEAD {
            return true;
        }
        self.leave();
        false
    }

    fn leave(&self) {
        self.calls.fetch_sub(1, Ordering::SeqCst);
    }

    /// Runs f on the driver's vtable unless the driver is dead.
    fn call<R>(&self, f: impl FnOnce(&Vt) -> R) -> Option<R> {
        if !self.enter() {
            return None;
        }
        let vt = self.res.lock().vt;
        let r = vt.map(|v| f(&v));
        self.leave();
        r
    }

    /// '<id> <state> <inflight> <fids> <pool> <mmio> <dma>', in bytes.
    pub fn stats(&self) -> String {
        let (inflight, chans, pool, mmio, dma) = {
            let r = self.res.lock();
            let chans: Vec<ChannelId> = r.chans.iter().map(|c| c.0).collect();
            let pool: usize = r.pool.values().map(|p| p.0).sum();
            let dma: usize = r.dma.values().map(|d| d.1).sum();
            (r.inflight.len(), chans, pool, r.mmio.values().sum::<usize>(), dma)
        };
        let fids: usize = chans.iter().map(|&c| msg::open_fids(c)).sum();
        format!("{} {} {inflight} {fids} {pool} {mmio} {dma}\n", self.id, self.state_name())
    }
}

struct Entry {
    d: Arc<Driver>,
    // None while being built.
    image: Option<Image>,
    // The window slot: guard, image, guard.
    slot: (usize, usize),
}

struct Reg {
    drivers: BTreeMap<u32, Entry>,
    next: u32,
    publisher: Option<&'static dyn EndpointPublisher>,
    router: Option<&'static dyn IrqRouter>,
    log: Option<fn(&str, &str)>,
}

// Rank 30 (mtoskrnl-design.md §4.1). Never held while driver code runs.
static REG: Mutex<Reg> =
    Mutex::new(30, Reg { drivers: BTreeMap::new(), next: 1, publisher: None, router: None, log: None });

/// Wires \srv\, IRQ routing and where driver log lines go (driver name,
/// text), and starts the thread that runs on_wake.
pub fn init(publisher: &'static dyn EndpointPublisher, router: &'static dyn IrqRouter, log: fn(&str, &str)) -> Result<(), MtStatus> {
    {
        let mut r = REG.lock();
        r.publisher = Some(publisher);
        r.router = Some(router);
        r.log = Some(log);
    }
    irq::start()
}

fn publisher() -> Result<&'static dyn EndpointPublisher, MtStatus> {
    REG.lock().publisher.ok_or(MTOS_ERR_UNSUPPORTED)
}

fn router() -> Result<&'static dyn IrqRouter, MtStatus> {
    REG.lock().router.ok_or(MTOS_ERR_UNSUPPORTED)
}

fn log(name: &str, text: &str) {
    let f = REG.lock().log;
    if let Some(f) = f {
        f(name, text);
    }
}

pub fn drivers() -> Vec<Arc<Driver>> {
    REG.lock().drivers.values().map(|e| e.d.clone()).collect()
}

// First fit in the window.
fn find_slot(r: &Reg, len: usize) -> Option<usize> {
    let mut used: Vec<(usize, usize)> = r.drivers.values().map(|e| e.slot).collect();
    used.sort();
    let mut at = SYS_BASE;
    for (s, l) in used {
        if s - at >= len {
            break;
        }
        at = s + l;
    }
    (SYS_BASE + SYS_SIZE - at >= len).then_some(at)
}

// 9C, beyond what base_rtl::elf64 checks.
fn check(elf: &elf64::Elf64) -> Result<(), MtStatus> {
    if elf.segments().any(|p| p.p_type == PT_TLS || p.p_type == PT_INTERP) {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    if elf.dynamic().any(|(t, _)| t == DT_NEEDED || t == DT_INIT_ARRAY) {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    Ok(())
}

/// MtLoadDriver: maps bytes, an MT_KIND_SYS image, calls its entry with
/// cfg, lets it use the I/O ports in ports, and returns its id.
pub fn load(bytes: &[u8], cfg: &[u8], ports: &[u16]) -> Result<u32, MtStatus> {
    let elf = elf64::parse(bytes, MACHINE, MT_KIND_SYS)?;
    let Note::Sys { kdrv_abi_version, entry_offset, name, .. } = elf.note else {
        return Err(MTOS_ERR_BAD_FORMAT);
    };
    if kdrv_abi_version != KDRV_ABI_VERSION {
        return Err(MTOS_ERR_ABI_MISMATCH);
    }
    check(&elf)?;
    let (lo, hi) = image::span(&elf)?;
    let len = (hi - lo) as usize + 2 * PAGE;
    let (d, slot) = {
        let mut r = REG.lock();
        if r.drivers.values().any(|e| e.d.name == name) {
            return Err(MTOS_ERR_EXISTS);
        }
        let slot = find_slot(&r, len).ok_or(MTOS_ERR_NO_MEM)?;
        let id = r.next;
        r.next += 1;
        let d = Arc::new_cyclic(|me: &Weak<Driver>| Driver {
            id,
            name: String::from(name),
            me: me.clone(),
            ports: ports.to_vec(),
            host: host::Host::new(id, me.as_ptr()),
            state: AtomicU8::new(LOADING),
            calls: AtomicU32::new(0),
            wake: AtomicBool::new(false),
            res: SpinLock::new(55, Irql::Dispatch, Res::default()),
        });
        r.drivers.insert(id, Entry { d: d.clone(), image: None, slot: (slot, len) });
        (d, slot)
    };
    let img = match Image::build(&elf, bytes, slot) {
        Ok(i) => i,
        Err(e) => {
            REG.lock().drivers.remove(&d.id);
            return Err(e);
        }
    };
    let entry = img.base.wrapping_add(entry_offset as usize);
    if let Some(e) = REG.lock().drivers.get_mut(&d.id) {
        e.image = Some(img);
    }
    // SAFETY: base_rtl::elf64 checked that entry_offset lies in an R|X
    // segment, now mapped executable with the instruction cache flushed.
    let entry: DriverEntryFn = unsafe { core::mem::transmute::<usize, DriverEntryFn>(entry) };
    let mut vt = MaybeUninit::<DriverVtable>::uninit();
    d.calls.fetch_add(1, Ordering::SeqCst);
    let st = entry(d.host.api(), ByteSlice { ptr: cfg.as_ptr(), len: cfg.len() }, vt.as_mut_ptr());
    d.calls.fetch_sub(1, Ordering::SeqCst);
    if st != MTOS_OK {
        log(name, &format!("entry failed: {st}"));
        bury(&d);
        return Err(st);
    }
    // SAFETY: an entry returning MTOS_OK has filled in the vtable (ABI).
    let vt = unsafe { vt.assume_init() };
    if vt.abi_version != KDRV_ABI_VERSION {
        bury(&d);
        return Err(MTOS_ERR_ABI_MISMATCH);
    }
    let v = Vt {
        ctx: vt.drv_ctx as usize,
        on_msg: vt.on_msg,
        on_flush: vt.on_flush,
        on_reply: vt.on_reply,
        on_unload: vt.on_unload,
        on_wake: vt.on_wake,
    };
    let early = {
        let mut r = d.res.lock();
        r.vt = Some(v);
        core::mem::take(&mut r.early)
    };
    d.state.store(RUNNING, Ordering::SeqCst);
    for (chan, rep) in early {
        deliver(&d, chan, rep);
    }
    Ok(d.id)
}

// Hands the driver the reply rep to its own request on chan.
fn deliver(d: &Driver, chan: u64, rep: Vec<u8>) {
    let tag = u16::from_le_bytes([rep[5], rep[6]]);
    d.call(|v| (v.on_reply)(v.ctx(), chan, tag, ByteSlice { ptr: rep.as_ptr(), len: rep.len() }));
}

/// MtUnloadDriver (mtoskrnl-design.md §7.3). Without force it refuses with
/// MTOS_ERR_BUSY while fids are open on the driver's endpoints or requests
/// to it do not end once flushed, and when its on_unload fails.
pub fn unload(id: u32, force: bool) -> Result<(), MtStatus> {
    let d = REG.lock().drivers.get(&id).map(|e| e.d.clone()).ok_or(MTOS_ERR_NOT_FOUND)?;
    let chans = d.res.lock().chans.clone();
    if !force && chans.iter().any(|&(c, _)| msg::open_fids(c) > 0) {
        return Err(MTOS_ERR_BUSY);
    }
    if d.state.compare_exchange(RUNNING, UNLOADING, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err(MTOS_ERR_BUSY);
    }
    let p = publisher()?;
    let back = |e: MtStatus| {
        for (c, n) in &chans {
            let _ = p.publish(n, *c);
        }
        d.state.store(RUNNING, Ordering::SeqCst);
        Err(e)
    };
    // 1: delist.
    for (_, n) in &chans {
        p.delist(n);
    }
    // 2: flush what is in flight and let it drain.
    let inflight: Vec<(u64, u16)> = d.res.lock().inflight.iter().copied().collect();
    for (c, t) in inflight {
        d.call(|v| (v.on_flush)(v.ctx(), c, t));
    }
    let end = ts::now().saturating_add(DRAIN_NS);
    while !d.res.lock().inflight.is_empty() && ts::now() < end {
        ts::sleep(10_000_000);
    }
    let left = core::mem::take(&mut d.res.lock().inflight);
    if !left.is_empty() && !force {
        d.res.lock().inflight = left;
        return back(MTOS_ERR_BUSY);
    }
    for (c, t) in left {
        let _ = msg::reply(ChannelId(c), rerror(t, MTOS_ERR_UNLOADING));
    }
    // 3: silence the hardware.
    irq::silence(&d);
    // 4: the driver's own teardown.
    let st = d.call(|v| (v.on_unload)(v.ctx())).unwrap_or(MTOS_OK);
    if st != MTOS_OK && !force {
        return back(st);
    }
    // 5: audit and unmap.
    bury(&d);
    Ok(())
}

// Marks d dead, waits for the threads inside it, takes back what it holds
// and unmaps it, unless leaked DMA keeps it mapped.
fn bury(d: &Arc<Driver>) {
    irq::silence(d);
    d.state.store(DEAD, Ordering::SeqCst);
    while d.calls.load(Ordering::SeqCst) != 0 {
        ts::sleep(1_000_000);
    }
    let (chans, clients, pool, mmio, dma) = {
        let mut r = d.res.lock();
        r.vt = None;
        (
            core::mem::take(&mut r.chans),
            core::mem::take(&mut r.clients),
            core::mem::take(&mut r.pool),
            core::mem::take(&mut r.mmio),
            r.dma.len(),
        )
    };
    if let Ok(p) = publisher() {
        for (_, n) in &chans {
            p.delist(n);
        }
    }
    for c in clients {
        msg::clunk_client(c, d.client());
    }
    host::release(pool, mmio);
    if dma != 0 {
        d.state.store(LEAKED, Ordering::SeqCst);
        log(&d.name, &format!("unloaded with {dma} DMA buffers: image kept"));
        return;
    }
    let e = REG.lock().drivers.remove(&d.id);
    if let Some(img) = e.and_then(|e| e.image) {
        img.free();
    }
}

/// A channel to a driver endpoint.
struct Ep(Arc<Driver>);

fn local(tag: u16, m: &Msg) -> Vec<u8> {
    let mut b = alloc::vec![0; 64];
    match encode(tag, m, &mut b) {
        Ok(n) => b[..n].to_vec(),
        Err(e) => rerror(tag, e),
    }
}

impl Endpoint for Ep {
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        let d = &self.0;
        let tag = u16::from_le_bytes([req[5], req[6]]);
        // Answered here: publish_endpoint opens the channel from inside the
        // driver's entry, before it has a vtable.
        if req[4] == TVERSION {
            let msize = u32::from_le_bytes([req[7], req[8], req[9], req[10]]);
            return Some(local(NO_TAG, &Msg::Rversion { msize: msize.min(DEFAULT_MSIZE), version: PROTO_VERSION }));
        }
        match d.state() {
            RUNNING => {}
            LOADING => return Some(rerror(tag, MTOS_ERR_BUSY)),
            _ => return Some(rerror(tag, MTOS_ERR_UNLOADING)),
        }
        if req[4] == TFLUSH && req.len() >= HEADER_LEN + 2 {
            // The old request ends before the Rflush (20A): if on_flush did
            // not answer it, it is cancelled here.
            let old = u16::from_le_bytes([req[7], req[8]]);
            d.call(|v| (v.on_flush)(v.ctx(), chan.0, old));
            if d.res.lock().inflight.remove(&(chan.0, old)) {
                let _ = msg::reply(chan, rerror(old, MTOS_ERR_CANCELLED));
            }
            return Some(local(tag, &Msg::Rflush));
        }
        d.res.lock().inflight.insert((chan.0, tag));
        let called = d.call(|v| (v.on_msg)(v.ctx(), ctx.client.0, chan.0, tag, ByteSlice { ptr: req.as_ptr(), len: req.len() }));
        if called.is_none() && d.res.lock().inflight.remove(&(chan.0, tag)) {
            return Some(rerror(tag, MTOS_ERR_UNLOADING));
        }
        None
    }
}

// HostApi::publish_endpoint.
fn publish(d: &Driver, name: &str) -> Result<ChannelId, MtStatus> {
    let me = d.me.upgrade().ok_or(MTOS_ERR_UNLOADING)?;
    let p = publisher()?;
    let c = msg::open_channel(Arc::new(Ep(me)))?;
    p.publish(name, c)?;
    d.res.lock().chans.push((c, String::from(name)));
    Ok(c)
}

// HostApi::reply_msg: only on the driver's own endpoints, and not yet from
// a DPC (no IRQs in M1).
fn reply(d: &Driver, chan: u64, tag: u16, m: &[u8]) -> Result<(), MtStatus> {
    if cpu().current_irql() >= Irql::Dispatch {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    if m.len() < HEADER_LEN || u16::from_le_bytes([m[5], m[6]]) != tag || m.len() > MAX_MSIZE as usize {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    {
        let mut r = d.res.lock();
        if !r.chans.iter().any(|c| c.0.0 == chan) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        r.inflight.remove(&(chan, tag));
    }
    msg::reply(ChannelId(chan), m.to_vec())
}

// HostApi::open_channel.
fn open(d: &Driver, name: &str) -> Result<ChannelId, MtStatus> {
    let c = publisher()?.lookup(name).ok_or(MTOS_ERR_NOT_FOUND)?;
    let mut r = d.res.lock();
    if !r.clients.contains(&c) {
        r.clients.push(c);
    }
    Ok(c)
}

// HostApi::send_msg: the reply comes back through on_reply.
fn send(d: &Driver, chan: u64, tag: u16, m: &[u8]) -> Result<(), MtStatus> {
    if m.len() < HEADER_LEN || u16::from_le_bytes([m[5], m[6]]) != tag {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    if !d.res.lock().clients.contains(&ChannelId(chan)) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let me = d.me.clone();
    let done: Reply = Arc::new(move |rep: Vec<u8>| {
        let Some(d) = me.upgrade() else {
            return;
        };
        {
            let mut r = d.res.lock();
            if r.vt.is_none() {
                if d.state() == LOADING {
                    r.early.push((chan, rep));
                }
                return;
            }
        }
        deliver(&d, chan, rep);
    });
    msg::send_client(ChannelId(chan), d.client(), m, done)
}
