// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Driver interrupts: an ISA IRQ routed to one of SLOTS device slots, the
//! driver's isr run at Device and its dpc at Dispatch. And wake, which has
//! the worker thread run a driver's on_wake at Passive: the way from a DPC
//! to code that may take locks and reply.

use alloc::sync::Weak;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, Ordering};

use base_abi::{MTOS_ERR_BUSY, MTOS_ERR_UNSUPPORTED, MTOS_WAIT_PRIVATE, MtStatus};
use base_kabi::{DpcFn, IsrFn};
use mtoskrnl_hal_core::{Irql, SpinLock, cpu};
use mtoskrnl_ke_ts as ts;

use crate::Driver;

/// Device interrupt slots; the HAL gives each its own vector.
pub const SLOTS: usize = 16;

/// Routes an ISA IRQ (0-15 in M1) to device slot s, unmasked, and masks it
/// again. mtoskrnl-ex implements it with the HAL and the firmware's
/// interrupt overrides.
pub trait IrqRouter: Sync {
    fn route(&self, irq: u32, slot: usize) -> Result<(), MtStatus>;
    fn unroute(&self, irq: u32);
}

#[derive(Clone)]
struct Irq {
    d: Weak<Driver>,
    irq: u32,
    isr: IsrFn,
    dpc: DpcFn,
    ctx: usize,
}

// Rank 80 at Device: taken in interrupt context, a leaf.
static IRQS: SpinLock<[Option<Irq>; SLOTS]> = SpinLock::new(80, Irql::Device, [const { None }; SLOTS]);

/// HostApi register_irq: no sharing, one slot per IRQ.
pub fn register(d: &Driver, irq: u32, isr: IsrFn, dpc: DpcFn, ctx: usize) -> Result<(), MtStatus> {
    if irq >= 16 || cpu().current_irql() != Irql::Passive {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    let r = crate::router()?;
    let slot = {
        let mut t = IRQS.lock();
        if t.iter().flatten().any(|e| e.irq == irq) {
            return Err(MTOS_ERR_BUSY);
        }
        let s = t.iter().position(Option::is_none).ok_or(MTOS_ERR_BUSY)?;
        t[s] = Some(Irq { d: d.me.clone(), irq, isr, dpc, ctx });
        s
    };
    if let Err(e) = r.route(irq, slot) {
        let _ = IRQS.lock()[slot].take();
        return Err(e);
    }
    d.res.lock().irqs.push(slot);
    Ok(())
}

/// Masks d's IRQs and frees their slots: no isr or dpc of d starts after
/// (unload step 3).
pub fn silence(d: &Driver) {
    let slots = core::mem::take(&mut d.res.lock().irqs);
    let r = crate::router().ok();
    for s in slots {
        let irq = IRQS.lock()[s].as_ref().map(|e| e.irq);
        if let (Some(i), Some(r)) = (irq, r) {
            r.unroute(i);
        }
        // Dropped outside the lock.
        let e = IRQS.lock()[s].take();
        drop(e);
    }
}

/// Slot s's interrupt, from the HAL's handler: the driver's isr at
/// Device, and its dpc queued if the isr says so.
pub fn interrupt(s: usize) {
    if s >= SLOTS {
        return;
    }
    let c = cpu();
    // SAFETY: lowered again below, on this CPU.
    let old = unsafe { c.raise_irql(Irql::Device) };
    let e = IRQS.lock()[s].clone();
    if let Some(d) = e.as_ref().and_then(|e| e.d.upgrade()) {
        if let Some(e) = e.filter(|_| d.enter()) {
            let more = (e.isr)(e.ctx as *mut c_void);
            d.leave();
            if more {
                let _ = ts::queue_dpc(dpc, s);
            }
        }
    }
    // SAFETY: old is what raise_irql returned above.
    unsafe { c.lower_irql(old) };
}

fn dpc(s: usize) {
    let e = IRQS.lock()[s].clone();
    if let Some(d) = e.as_ref().and_then(|e| e.d.upgrade()) {
        if let Some(e) = e.filter(|_| d.enter()) {
            (e.dpc)(e.ctx as *mut c_void);
            d.leave();
        }
    }
}

// Bumped by every wake: the worker's futex.
static WAKES: AtomicU32 = AtomicU32::new(0);

/// HostApi wake: from Passive or Dispatch.
pub fn wake(d: &Driver) -> Result<(), MtStatus> {
    if cpu().current_irql() > Irql::Dispatch {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    d.wake.store(true, Ordering::SeqCst);
    WAKES.fetch_add(1, Ordering::SeqCst);
    ts::futex_wake(0, WAKES.as_ptr() as usize, MTOS_WAIT_PRIVATE, 1)?;
    Ok(())
}

// Runs on_wake for every driver that asked, then sleeps until one asks.
fn worker(_: usize) {
    loop {
        let seen = WAKES.load(Ordering::SeqCst);
        for d in crate::drivers() {
            if d.wake.swap(false, Ordering::SeqCst) {
                d.call(|v| (v.on_wake)(v.ctx()));
            }
        }
        let same = || WAKES.load(Ordering::SeqCst) == seen;
        let _ = ts::futex_wait(0, WAKES.as_ptr() as usize, MTOS_WAIT_PRIVATE, &same, u64::MAX);
    }
}

pub fn start() -> Result<(), MtStatus> {
    ts::spawn(worker, 0).map(|_| ())
}
