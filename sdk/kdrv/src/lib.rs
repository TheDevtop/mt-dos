// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ring 0 drivers as base-proto Servers. A driver implements Server and
//! Driver; export_kdrv! turns it into a sys-*.sys: the MT_KIND_SYS note,
//! mt_driver_entry, the DriverVtable, a global allocator on the kernel's
//! pool and a panic handler.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod host;
mod serve;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::fmt::{self, Write};
use core::ops::{Deref, DerefMut};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, Ordering};

use base_abi::{MTOS_ERR_BUSY, MTOS_ERR_CANCELLED, MTOS_ERR_INVALID_ARG, MTOS_ERR_WOULD_BLOCK, MTOS_OK, MtStatus, MT_KIND_SYS};
use base_kabi::KDRV_ABI_VERSION;
use base_proto::{ClientId, MAX_MSIZE, Msg, NO_TAG, ReqCtx, Server, decode};

pub use base_kabi::{ByteSlice, DriverVtable, HostApi, PciAddr};
pub use host::Host;

/// What export_kdrv! needs besides the Server.
pub trait Driver: Server + Send + Sized {
    /// The name in the driver's MT_KIND_SYS note, as \dev\kdrv\ lists it.
    const NAME: &'static str;
    /// Called once, from mt_driver_entry; publishes the driver's endpoints.
    fn init(host: Host, cfg: &[u8]) -> Result<Self, MtStatus>;
    /// The last call before the kernel unmaps the driver. An error refuses
    /// an unload that is not forced.
    fn unload(&mut self) -> Result<(), MtStatus> {
        Ok(())
    }
}

static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

/// The kernel, once mt_driver_entry has run: for code with no Host at
/// hand, such as an isr.
pub fn host() -> Option<Host> {
    let p = HOST.load(Ordering::Acquire);
    // SAFETY: set once by entry from the kernel's HostApi, which stays
    // valid while the driver is loaded.
    (!p.is_null()).then(|| Host(unsafe { &*p }))
}

/// The global allocator export_kdrv! installs: the kernel's non-paged
/// pool, which it frees at unload if the driver did not.
pub struct Pool;

// SAFETY: alloc and dealloc pass the layout through to the kernel's pool,
// which honours size and alignment.
unsafe impl GlobalAlloc for Pool {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        match host() {
            Some(h) => (h.0.alloc)(h.0.host_ctx, l.size(), l.align(), true),
            None => ptr::null_mut(),
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if let Some(h) = host() {
            (h.0.dealloc)(h.0.host_ctx, p, l.size(), l.align());
        }
    }
}

// A lock whose waiters yield the CPU. The driver behind drv_ctx is one:
// the kernel may enter it from several threads at once, and Server takes
// &mut self.
struct Lock<T> {
    busy: AtomicBool,
    d: UnsafeCell<T>,
}

// SAFETY: the lock hands out the T to one thread at a time.
unsafe impl<T: Send> Sync for Lock<T> {}

struct Guard<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    const fn new(v: T) -> Lock<T> {
        Lock { busy: AtomicBool::new(false), d: UnsafeCell::new(v) }
    }

    fn lock(&self, h: Host) -> Guard<'_, T> {
        while self.busy.swap(true, Ordering::Acquire) {
            h.yield_now();
        }
        Guard(self)
    }
}

impl<D> Deref for Guard<'_, D> {
    type Target = D;
    fn deref(&self) -> &D {
        // SAFETY: the guard holds the lock.
        unsafe { &*self.0.d.get() }
    }
}

impl<D> DerefMut for Guard<'_, D> {
    fn deref_mut(&mut self) -> &mut D {
        // SAFETY: the guard holds the lock.
        unsafe { &mut *self.0.d.get() }
    }
}

impl<D> Drop for Guard<'_, D> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

// A request the driver answered MTOS_ERR_WOULD_BLOCK: served again after
// every later request and every wake, until it no longer blocks.
struct Parked {
    chan: u64,
    ctx: ReqCtx,
    req: Vec<u8>,
}

// The driver behind drv_ctx and its parked requests.
struct Slot<D> {
    d: D,
    parked: Vec<Parked>,
}

// Replies to send once the driver's lock is let go: (chan, tag, reply).
type Out = Vec<(u64, u16, Vec<u8>)>;

/// # Safety
/// ctx must be the Lock<Slot<D>> entry made, not yet freed by on_unload.
unsafe fn slot<'a, D>(ctx: *mut c_void) -> &'a Lock<Slot<D>> {
    // SAFETY: the caller's contract.
    unsafe { &*(ctx as *const Lock<Slot<D>>) }
}

fn blocked(r: &[u8]) -> bool {
    matches!(decode(r, MAX_MSIZE), Ok((_, Msg::Rerror { status: MTOS_ERR_WOULD_BLOCK, .. })))
}

// Serving one parked request can unblock another, so go round until
// nothing moves.
fn retry<D: Driver>(s: &mut Slot<D>, out: &mut Out) {
    loop {
        let mut moved = false;
        let mut i = 0;
        while i < s.parked.len() {
            let r = serve::serve(&mut s.d, s.parked[i].ctx, &s.parked[i].req);
            if blocked(&r) {
                i += 1;
                continue;
            }
            let p = s.parked.remove(i);
            out.push((p.chan, p.ctx.tag, r));
            moved = true;
        }
        if !moved {
            return;
        }
    }
}

fn send_out(h: Host, out: Out) {
    for (chan, tag, r) in out {
        let _ = h.reply(chan, tag, &r);
    }
}

// Replies to the driver's own requests, by tag, until call takes them. A
// reply may arrive inside send_msg, on the calling thread, so this is not
// the driver's lock.
static PENDING: Lock<BTreeMap<u16, Option<Vec<u8>>>> = Lock::new(BTreeMap::new());
static NEXT_TAG: AtomicU16 = AtomicU16::new(0);

impl Host {
    /// Sends m on chan (from open) and waits for its reply, returned
    /// whole; an Rerror comes back as its status. m's tag is chosen here.
    pub fn call(&self, chan: u64, m: &Msg) -> Result<Vec<u8>, MtStatus> {
        let tag = {
            let mut p = PENDING.lock(*self);
            let t = (0..=u16::MAX)
                .map(|_| NEXT_TAG.fetch_add(1, Ordering::Relaxed))
                .find(|t| *t != NO_TAG && !p.contains_key(t))
                .ok_or(MTOS_ERR_BUSY)?;
            p.insert(t, None);
            t
        };
        let r = serve::encode_vec(tag, m).and_then(|req| self.send(chan, tag, &req));
        if let Err(e) = r {
            PENDING.lock(*self).remove(&tag);
            return Err(e);
        }
        let rep = loop {
            {
                let mut p = PENDING.lock(*self);
                if p.get(&tag).is_some_and(Option::is_some) {
                    break p.remove(&tag).flatten().unwrap_or_default();
                }
            }
            self.yield_now();
        };
        match decode(&rep, MAX_MSIZE)? {
            (_, Msg::Rerror { status, .. }) => Err(status),
            _ => Ok(rep),
        }
    }
}

extern "C" fn on_msg<D: Driver>(ctx: *mut c_void, client: u64, chan: u64, tag: u16, req: ByteSlice) {
    let Some(h) = host() else {
        return;
    };
    // SAFETY: the kernel passes the request for the call's duration.
    let req = unsafe { core::slice::from_raw_parts(req.ptr, req.len) };
    // SAFETY: the kernel passes the drv_ctx of our vtable, and calls
    // nothing after on_unload.
    let s = unsafe { slot::<D>(ctx) };
    let mut out = Out::new();
    {
        let mut g = s.lock(h);
        let ctx = ReqCtx { client: ClientId(client), tag };
        let r = serve::serve(&mut g.d, ctx, req);
        if blocked(&r) {
            g.parked.push(Parked { chan, ctx, req: req.to_vec() });
        } else {
            out.push((chan, tag, r));
        }
        retry(&mut g, &mut out);
    }
    send_out(h, out);
}

// Only a parked request can still be in flight: it is answered cancelled
// before the kernel's Rflush (20A).
extern "C" fn on_flush<D: Driver>(ctx: *mut c_void, chan: u64, old_tag: u16) {
    let Some(h) = host() else {
        return;
    };
    // SAFETY: as in on_msg.
    let s = unsafe { slot::<D>(ctx) };
    let p = {
        let mut g = s.lock(h);
        let i = g.parked.iter().position(|p| p.chan == chan && p.ctx.tag == old_tag);
        i.map(|i| g.parked.remove(i))
    };
    if p.is_some() {
        let _ = h.reply(chan, old_tag, &serve::rerror(old_tag, MTOS_ERR_CANCELLED));
    }
}

extern "C" fn on_wake<D: Driver>(ctx: *mut c_void) {
    let Some(h) = host() else {
        return;
    };
    // SAFETY: as in on_msg.
    let s = unsafe { slot::<D>(ctx) };
    let mut out = Out::new();
    retry(&mut s.lock(h), &mut out);
    send_out(h, out);
}

extern "C" fn on_reply(_: *mut c_void, _: u64, tag: u16, resp: ByteSlice) {
    let Some(h) = host() else {
        return;
    };
    // SAFETY: the kernel passes the reply for the call's duration.
    let resp = unsafe { core::slice::from_raw_parts(resp.ptr, resp.len) };
    if let Some(s) = PENDING.lock(h).get_mut(&tag) {
        *s = Some(resp.to_vec());
    }
}

extern "C" fn on_unload<D: Driver>(ctx: *mut c_void) -> u32 {
    let Some(h) = host() else {
        return MTOS_ERR_INVALID_ARG;
    };
    // SAFETY: as in on_msg.
    if let Err(e) = unsafe { slot::<D>(ctx) }.lock(h).d.unload() {
        return e;
    }
    // SAFETY: entry made ctx with Box::into_raw, and once on_unload
    // succeeds the kernel never enters the driver again.
    drop(unsafe { Box::from_raw(ctx as *mut Lock<Slot<D>>) });
    MTOS_OK
}

/// mt_driver_entry for D; export_kdrv! calls it.
///
/// # Safety
/// Only from mt_driver_entry: host is the kernel's HostApi, cfg readable
/// for the call, out a vtable to fill.
#[doc(hidden)]
pub unsafe fn entry<D: Driver>(host: *const HostApi, cfg: ByteSlice, out: *mut DriverVtable) -> u32 {
    HOST.store(host as *mut HostApi, Ordering::Release);
    let Some(h) = self::host() else {
        return MTOS_ERR_INVALID_ARG;
    };
    let cfg = if cfg.len == 0 {
        &[][..]
    } else {
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(cfg.ptr, cfg.len) }
    };
    let d = match D::init(h, cfg) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let s = Box::into_raw(Box::new(Lock::new(Slot { d, parked: Vec::new() })));
    let vt = DriverVtable {
        abi_version: KDRV_ABI_VERSION,
        drv_ctx: s as *mut c_void,
        on_msg: on_msg::<D>,
        on_flush: on_flush::<D>,
        on_reply,
        on_unload: on_unload::<D>,
        on_wake: on_wake::<D>,
    };
    // SAFETY: the caller's contract.
    unsafe { out.write(vt) };
    MTOS_OK
}

// The MT_KIND_SYS note (mtos-design.md §7.2) in two parts; tgt/sys.ld
// puts entry_offset between them. desc: kdrv_abi_version, entry_offset,
// flags, name_len, name.

#[doc(hidden)]
pub const fn note_head(name: &str) -> [u8; 24] {
    let descsz = 18 + name.len() as u32;
    let w = [5u32.to_le_bytes(), descsz.to_le_bytes(), MT_KIND_SYS.to_le_bytes()];
    let n = *b"MTOS\0\0\0\0";
    let v = KDRV_ABI_VERSION.to_le_bytes();
    let mut b = [0u8; 24];
    let mut i = 0;
    while i < 24 {
        b[i] = match i {
            0..12 => w[i / 4][i % 4],
            12..20 => n[i - 12],
            _ => v[i - 20],
        };
        i += 1;
    }
    b
}

#[doc(hidden)]
pub const fn tail_len(name: &str) -> usize {
    (6 + name.len()).next_multiple_of(4)
}

#[doc(hidden)]
pub const fn note_tail<const N: usize>(name: &str) -> [u8; N] {
    assert!(!name.is_empty() && name.len() <= u16::MAX as usize && N == tail_len(name));
    let name = name.as_bytes();
    let mut b = [0u8; N];
    let l = (name.len() as u16).to_le_bytes();
    b[4] = l[0];
    b[5] = l[1];
    let mut i = 0;
    while i < name.len() {
        b[6 + i] = name[i];
        i += 1;
    }
    b
}

// A panic message, cut to fit.
struct Line {
    buf: [u8; 256],
    n: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            if self.n + c.len_utf8() > self.buf.len() {
                break;
            }
            self.n += c.encode_utf8(&mut self.buf[self.n..]).len();
        }
        Ok(())
    }
}

/// The panic handler export_kdrv! installs: the panic is logged and the
/// thread yields forever; the kernel goes on.
#[doc(hidden)]
pub fn panic(p: &core::panic::PanicInfo) -> ! {
    let Some(h) = host() else {
        loop {
            core::hint::spin_loop();
        }
    };
    let mut l = Line { buf: [0; 256], n: 0 };
    let _ = write!(l, "panic: {}", p.message());
    h.log(core::str::from_utf8(&l.buf[..l.n]).unwrap_or("panic"));
    loop {
        h.yield_now();
    }
}

/// Makes the crate a sys-*.sys around the Driver t.
#[macro_export]
macro_rules! export_kdrv {
    ($t:ty) => {
        #[unsafe(link_section = ".mtdrv.head")]
        #[used]
        static MTDRV_HEAD: [u8; 24] = $crate::note_head(<$t as $crate::Driver>::NAME);
        #[unsafe(link_section = ".mtdrv.tail")]
        #[used]
        static MTDRV_TAIL: [u8; $crate::tail_len(<$t as $crate::Driver>::NAME)] =
            $crate::note_tail(<$t as $crate::Driver>::NAME);

        #[global_allocator]
        static MTDRV_POOL: $crate::Pool = $crate::Pool;

        /// The driver's entry (base_kabi::DriverEntryFn).
        ///
        /// # Safety
        /// The kernel calls it once, with a valid HostApi and a vtable to fill.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn mt_driver_entry(
            host: *const $crate::HostApi,
            cfg: $crate::ByteSlice,
            out: *mut $crate::DriverVtable,
        ) -> u32 {
            // SAFETY: the same contract as entry's.
            unsafe { $crate::entry::<$t>(host, cfg, out) }
        }

        #[panic_handler]
        fn mtdrv_panic(p: &core::panic::PanicInfo) -> ! {
            $crate::panic(p)
        }
    };
}
