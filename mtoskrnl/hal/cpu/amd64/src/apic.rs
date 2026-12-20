// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Local APIC in x2APIC mode (MSRs only, so nothing to map), its timer, and
//! the TSC clock, both calibrated once against PIT channel 2.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::{MTOS_ERR_UNSUPPORTED, MtStatus};

use crate::cpu::{has_feature, inb, outb, rdmsr, wrmsr};

/// Timer and dispatch interrupts share vector class 2, so CR8 at Dispatch
/// holds both off until the IRQL drops: the LAPIC keeps them pending.
pub const VEC_TIMER: u8 = 0x20;
pub const VEC_DISPATCH: u8 = 0x21;
pub const VEC_SPURIOUS: u8 = 0xFF;
/// Device interrupts take the 16 vectors from here: class 3, held off at
/// Irql::Device (CR8 13), not at Dispatch.
pub const VEC_DEVICE: u8 = 0x30;
pub const DEVICE_SLOTS: u8 = 16;

pub const HZ: u64 = 100;

const MSR_APIC_BASE: u32 = 0x1B;
const MSR_EOI: u32 = 0x80B;
const MSR_SVR: u32 = 0x80F;
const MSR_LVT_TIMER: u32 = 0x832;
const MSR_TIMER_INIT: u32 = 0x838;
const MSR_TIMER_CUR: u32 = 0x839;
const MSR_TIMER_DIV: u32 = 0x83E;
const MSR_SELF_IPI: u32 = 0x83F;

const LVT_MASKED: u64 = 1 << 16;
const LVT_PERIODIC: u64 = 1 << 17;
const DIV_16: u64 = 0b0011;

const PIT_HZ: u64 = 1_193_182;

static TSC_HZ: AtomicU64 = AtomicU64::new(0);
static TSC0: AtomicU64 = AtomicU64::new(0);

pub fn rdtsc() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: rdtsc only reads the time-stamp counter.
    unsafe { asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags)) };
    (hi as u64) << 32 | lo as u64
}

pub fn monotonic_ns() -> u64 {
    let hz = TSC_HZ.load(Ordering::Relaxed);
    if hz == 0 {
        return 0;
    }
    let d = rdtsc().wrapping_sub(TSC0.load(Ordering::Relaxed));
    (d as u128 * 1_000_000_000 / hz as u128) as u64
}

pub fn eoi() {
    // SAFETY: the EOI MSR exists once x2APIC mode is on.
    unsafe { wrmsr(MSR_EOI, 0) };
}

pub fn self_ipi(vector: u8) {
    // SAFETY: as eoi.
    unsafe { wrmsr(MSR_SELF_IPI, vector as u64) };
}

/// Busy-waits one PIT period of 1/HZ and returns (TSC ticks, LAPIC timer
/// ticks at divide 16) for it.
///
/// # Safety
/// Ports 0x42/0x43/0x61 must be the legacy PIT and speaker gate.
unsafe fn calibrate() -> (u64, u64) {
    let count = PIT_HZ / HZ;
    // SAFETY: the caller vouches for the PIT ports; x2APIC is on.
    unsafe {
        // Channel 2 gate on, speaker off; mode 0 raises OUT2 at terminal count.
        let gate = inb(0x61) & !0x03;
        outb(0x61, gate | 0x01);
        outb(0x43, 0xB0);
        outb(0x42, count as u8);
        outb(0x42, (count >> 8) as u8);
        wrmsr(MSR_LVT_TIMER, LVT_MASKED);
        wrmsr(MSR_TIMER_DIV, DIV_16);
        let t0 = rdtsc();
        wrmsr(MSR_TIMER_INIT, u32::MAX as u64);
        while inb(0x61) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        let left = rdmsr(MSR_TIMER_CUR);
        let t1 = rdtsc();
        wrmsr(MSR_TIMER_INIT, 0);
        outb(0x61, gate);
        (t1 - t0, u32::MAX as u64 - left)
    }
}

/// Masks the 8259 PICs, switches the LAPIC to x2APIC mode, calibrates the
/// clocks and starts the periodic HZ timer. Returns the TSC frequency.
///
/// # Safety
/// Once, on the boot CPU, after crate::init, with interrupts disabled.
pub unsafe fn init() -> Result<u64, MtStatus> {
    if !has_feature(1, 2, 21) {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    // SAFETY: the PIC ports and APIC MSRs are architectural on a PC with
    // x2APIC (checked above); interrupts are off (caller).
    unsafe {
        outb(0x21, 0xFF);
        outb(0xA1, 0xFF);
        wrmsr(MSR_APIC_BASE, rdmsr(MSR_APIC_BASE) | 1 << 11 | 1 << 10);
        wrmsr(MSR_SVR, 0x100 | VEC_SPURIOUS as u64);
        let (tsc, lapic) = calibrate();
        TSC0.store(rdtsc(), Ordering::Relaxed);
        TSC_HZ.store(tsc * HZ, Ordering::Relaxed);
        wrmsr(MSR_LVT_TIMER, LVT_PERIODIC | VEC_TIMER as u64);
        wrmsr(MSR_TIMER_DIV, DIV_16);
        wrmsr(MSR_TIMER_INIT, lapic);
        Ok(tsc * HZ)
    }
}
