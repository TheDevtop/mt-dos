// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! GICv2 (GIC-400 on the BCM2711, the default on QEMU virt), the IRQL kept
//! in its priority mask, and the generic timer's virtual counter.

use core::arch::asm;
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU64, AtomicUsize, Ordering};

use base_abi::{MTOS_ERR_INVALID_ARG, MtStatus};
use mtoskrnl_hal_core::{Irq, Irql, MAX_CPUS, handlers};

pub const HZ: u64 = 100;
pub const DEVICE_SLOTS: usize = 16;

// The architected virtual timer's PPI, the same on QEMU virt and the
// BCM2711, and the SGI that asks for a dispatch interrupt.
const TIMER: u32 = 27;
const SGI_DISPATCH: u32 = 1;
const SPURIOUS: u32 = 1020;

// Lower is more urgent. Timer and dispatch share one priority, so the mask
// at Dispatch holds both pending; devices sit above it, held at Device.
const PRIO_DEVICE: u8 = 0x80;
const PRIO_DISPATCH: u8 = 0xA0;
// GICC_PMR per Irql: an interrupt is signalled if its priority is lower.
const PMR: [u32; 5] = [0xF0, 0xF0, PRIO_DISPATCH as u32, PRIO_DEVICE as u32, 0x00];

const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_IIDR: usize = 0x008;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_ICPENDR: usize = 0x280;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xC00;
const GICD_SGIR: usize = 0xF00;
const GICC_CTLR: usize = 0x00;
const GICC_PMR: usize = 0x04;
const GICC_BPR: usize = 0x08;
const GICC_IAR: usize = 0x0C;
const GICC_EOIR: usize = 0x10;

static GICD: AtomicUsize = AtomicUsize::new(0);
static GICC: AtomicUsize = AtomicUsize::new(0);
static IRQL: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
// The INTID each device slot is routed from, 0 if none.
static SLOTS: [AtomicU16; DEVICE_SLOTS] = [const { AtomicU16::new(0) }; DEVICE_SLOTS];
static FREQ: AtomicU64 = AtomicU64::new(0);
static T0: AtomicU64 = AtomicU64::new(0);

fn rd(base: &AtomicUsize, reg: usize) -> u32 {
    // SAFETY: init stored a mapping of the GIC's register frame; every
    // reg is a register within it.
    unsafe { ((base.load(Ordering::Relaxed) + reg) as *const u32).read_volatile() }
}

fn wr(base: &AtomicUsize, reg: usize, v: u32) {
    // SAFETY: as rd.
    unsafe { ((base.load(Ordering::Relaxed) + reg) as *mut u32).write_volatile(v) }
}

fn wr8(base: &AtomicUsize, reg: usize, v: u8) {
    // SAFETY: as rd; the priority and target registers take byte writes.
    unsafe { ((base.load(Ordering::Relaxed) + reg) as *mut u8).write_volatile(v) }
}

fn cpu() -> usize {
    let v: u64;
    // SAFETY: reading MPIDR_EL1 has no side effects.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v as usize & 0xFF
}

pub fn irql() -> Irql {
    match IRQL[cpu()].load(Ordering::Relaxed) {
        0 => Irql::Passive,
        1 => Irql::Apc,
        2 => Irql::Dispatch,
        3 => Irql::Device,
        _ => Irql::High,
    }
}

/// Before init only the value is kept: interrupts are still off then.
pub fn set_irql(l: Irql) {
    // An interrupt between the store and the PMR write would find the new
    // level with the GIC still at the old one: IRQs stay off across both.
    let daif: u64;
    // SAFETY: masks IRQs on this CPU; restored below.
    unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    IRQL[cpu()].store(l as u8, Ordering::Relaxed);
    if GICC.load(Ordering::Relaxed) != 0 {
        wr(&GICC, GICC_PMR, PMR[l as usize]);
        // The read completes the write: an interrupt the GIC still signals
        // after it reads back as spurious from GICC_IAR.
        rd(&GICC, GICC_PMR);
    }
    // SAFETY: puts back the mask as it was.
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nomem, nostack, preserves_flags)) };
}

/// Distributor version register: a read through the mapping init made.
pub fn version() -> Option<u32> {
    (GICD.load(Ordering::Relaxed) != 0).then(|| rd(&GICD, GICD_IIDR))
}

/// Disables and clears every SPI, gives the timer and dispatch interrupts
/// their priority and turns both interfaces on.
///
/// # Safety
/// Once, interrupts disabled; gicd and gicc map the distributor and CPU
/// interface for good.
pub unsafe fn init(gicd: usize, gicc: usize) {
    GICD.store(gicd, Ordering::Relaxed);
    wr(&GICD, GICD_CTLR, 0);
    let lines = 32 * ((rd(&GICD, GICD_TYPER) & 0x1F) as usize + 1);
    for i in (32..lines).step_by(32) {
        wr(&GICD, GICD_ICENABLER + i / 8, u32::MAX);
        wr(&GICD, GICD_ICPENDR + i / 8, u32::MAX);
    }
    for id in [TIMER, SGI_DISPATCH] {
        wr8(&GICD, GICD_IPRIORITYR + id as usize, PRIO_DISPATCH);
    }
    wr(&GICD, GICD_ISENABLER, 1 << TIMER | 1 << SGI_DISPATCH);
    wr(&GICD, GICD_CTLR, 1);
    GICC.store(gicc, Ordering::Relaxed);
    wr(&GICC, GICC_BPR, 0);
    set_irql(irql());
    wr(&GICC, GICC_CTLR, 1);
}

/// Routes SPI intid to device slot slot on this CPU.
pub fn route(intid: u32, slot: usize, level: bool) -> Result<(), MtStatus> {
    if !(32..SPURIOUS).contains(&intid) || slot >= DEVICE_SLOTS {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let id = intid as usize;
    SLOTS[slot].store(intid as u16, Ordering::Relaxed);
    let cfg = GICD_ICFGR + id / 16 * 4;
    let shift = id % 16 * 2;
    let edge = if level { 0 } else { 2 };
    wr(&GICD, cfg, rd(&GICD, cfg) & !(3 << shift) | edge << shift);
    wr8(&GICD, GICD_IPRIORITYR + id, PRIO_DEVICE);
    wr8(&GICD, GICD_ITARGETSR + id, 1 << cpu());
    wr(&GICD, GICD_ISENABLER + id / 32 * 4, 1 << (id % 32));
    Ok(())
}

pub fn mask(intid: u32) {
    if !(32..SPURIOUS).contains(&intid) {
        return;
    }
    let id = intid as usize;
    wr(&GICD, GICD_ICENABLER + id / 32 * 4, 1 << (id % 32));
    for s in &SLOTS {
        let _ = s.compare_exchange(intid as u16, 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

pub fn send_dispatch() {
    // Target list filter 2: this CPU only.
    wr(&GICD, GICD_SGIR, 2 << 24 | SGI_DISPATCH);
}

/// Acknowledges the pending interrupt and hands it to the kernel. The EOI
/// comes first, as the handler may switch threads; the timer's level
/// output is rearmed before it.
pub fn irq(from_user: bool) {
    let iar = rd(&GICC, GICC_IAR);
    let id = iar & 0x3FF;
    if id >= SPURIOUS {
        return;
    }
    if id == TIMER {
        rearm();
    }
    wr(&GICC, GICC_EOIR, iar);
    let irq = match id {
        TIMER => Irq::Timer,
        SGI_DISPATCH => Irq::Dispatch,
        _ => match SLOTS.iter().position(|s| s.load(Ordering::Relaxed) as u32 == id) {
            Some(s) => Irq::Device(s),
            None => return,
        },
    };
    if let Some(h) = handlers() {
        h.irq(irq, from_user);
    }
}

fn counter() -> u64 {
    let v: u64;
    // SAFETY: CNTVCT_EL0 is readable at EL1; isb keeps the read in order.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn rearm() {
    let tval = FREQ.load(Ordering::Relaxed) / HZ;
    // SAFETY: the virtual timer is this kernel's alone.
    unsafe { asm!("msr cntv_tval_el0, {}", in(reg) tval, options(nomem, nostack, preserves_flags)) };
}

pub fn monotonic_ns() -> u64 {
    let hz = FREQ.load(Ordering::Relaxed);
    if hz == 0 {
        return 0;
    }
    let d = counter().wrapping_sub(T0.load(Ordering::Relaxed));
    (d as u128 * 1_000_000_000 / hz as u128) as u64
}

/// Starts the virtual timer at HZ and returns the counter frequency.
///
/// # Safety
/// Once, after init, interrupts disabled.
pub unsafe fn init_timer() -> u64 {
    let hz: u64;
    // SAFETY: CNTFRQ_EL0 is set by the firmware and only read here.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack, preserves_flags)) };
    FREQ.store(hz, Ordering::Relaxed);
    T0.store(counter(), Ordering::Relaxed);
    rearm();
    // SAFETY: enables the virtual timer, unmasked; its PPI is set up in init.
    unsafe { asm!("msr cntv_ctl_el0, {}", "isb", in(reg) 1u64, options(nomem, nostack, preserves_flags)) };
    hz
}
