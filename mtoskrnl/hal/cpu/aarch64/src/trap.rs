// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The EL1 vector table: exceptions, IRQs and `svc #0` from EL0.

use core::arch::{asm, global_asm};

use mtoskrnl_hal_core::{KSTACK_BASE, KSTACK_SIZE, Trap, TrapKind, handlers};

use crate::{gic, user};

/// Register state saved by the vectors, lowest address first.
#[repr(C)]
#[derive(Debug)]
pub struct TrapFrame {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub elr: u64,
    pub spsr: u64,
    pub esr: u64,
    pub far: u64,
}

const FRAME: usize = size_of::<TrapFrame>();
const _: () = assert!(FRAME % 16 == 0);

// What the vectors pass mtos_trap_dispatch.
const EL1_SYNC: u64 = 0;
const EL1_IRQ: u64 = 1;
const EL0_SYNC: u64 = 2;
const EL0_IRQ: u64 = 3;
const UNEXPECTED: u64 = 4;

const EC_SVC64: u64 = 0x15;
const EC_IABT_EL0: u64 = 0x20;
const EC_IABT_EL1: u64 = 0x21;
const EC_DABT_EL0: u64 = 0x24;
const EC_DABT_EL1: u64 = 0x25;

const OVERFLOW_STACK: usize = 16 * 1024;

#[repr(C, align(16))]
struct Stack([u8; OVERFLOW_STACK]);

static mut OVERFLOW_STACK_MEM: Stack = Stack([0; OVERFLOW_STACK]);

#[unsafe(no_mangle)]
extern "C" fn mtos_trap_dispatch(f: &mut TrapFrame, kind: u64) {
    match kind {
        EL1_IRQ | EL0_IRQ => gic::irq(kind == EL0_IRQ),
        EL1_SYNC | EL0_SYNC => sync(f, kind == EL0_SYNC),
        _ => trap(f, TrapKind::Other, false),
    }
}

fn sync(f: &mut TrapFrame, from_user: bool) {
    let ec = f.esr >> 26 & 0x3F;
    if from_user && ec == EC_SVC64 {
        let a = [f.x[0], f.x[1], f.x[2], f.x[3], f.x[4], f.x[5]].map(|r| r as usize);
        // SAFETY: the handler may block; the frame is restored with
        // interrupts off again.
        unsafe { asm!("msr daifclr, #2", options(nomem, nostack)) };
        f.x[0] = match handlers() {
            Some(h) => h.syscall(f.x[8] as u32, a) as u64,
            None => base_abi::MTOS_ERR_UNSUPPORTED as u64,
        };
        // SAFETY: masks interrupts for the return path.
        unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
        return;
    }
    if ec == EC_DABT_EL1 && user::fixup(f) {
        return;
    }
    let kind = match ec {
        EC_IABT_EL0 | EC_IABT_EL1 | EC_DABT_EL0 | EC_DABT_EL1 => TrapKind::PageFault,
        _ => TrapKind::Other,
    };
    trap(f, kind, from_user);
}

fn trap(f: &TrapFrame, kind: TrapKind, from_user: bool) {
    let t = Trap { kind, code: f.esr >> 26 & 0x3F, info: f.esr, pc: f.elr as usize, addr: f.far as usize, from_user };
    if let Some(h) = handlers() {
        h.trap(&t);
        return;
    }
    halt()
}

/// A kernel stack ran into its guard: reported as the page fault the push
/// would have been, from the overflow stack.
#[unsafe(no_mangle)]
extern "C" fn mtos_stack_overflow(sp: u64, elr: u64) -> ! {
    let t = Trap { kind: TrapKind::PageFault, code: EC_DABT_EL1, info: 0, pc: elr as usize, addr: sp as usize, from_user: false };
    if let Some(h) = handlers() {
        h.trap(&t);
    }
    halt()
}

fn halt() -> ! {
    loop {
        // SAFETY: parks the CPU with interrupts masked.
        unsafe { asm!("msr daifset, #0xf", "wfi", options(nomem, nostack)) };
    }
}

// Each vector saves a TrapFrame and calls mtos_trap_dispatch(frame, kind).
// Kernel vectors first check that the frame does not land in a kernel
// stack's guard (the lower half of its KSTACK_SLOT): pushing there would
// fault again, forever. TPIDR_EL1, unused otherwise, holds x0 meanwhile.
global_asm!(
    ".macro save_rest",
    "stp x0, x1, [sp, #0]",
    "stp x2, x3, [sp, #16]",
    "stp x4, x5, [sp, #32]",
    "stp x6, x7, [sp, #48]",
    "stp x8, x9, [sp, #64]",
    "stp x10, x11, [sp, #80]",
    "stp x12, x13, [sp, #96]",
    "stp x14, x15, [sp, #112]",
    "stp x16, x17, [sp, #128]",
    "stp x18, x19, [sp, #144]",
    "stp x20, x21, [sp, #160]",
    "stp x22, x23, [sp, #176]",
    "stp x24, x25, [sp, #192]",
    "stp x26, x27, [sp, #208]",
    "stp x28, x29, [sp, #224]",
    "mrs x9, sp_el0",
    "stp x30, x9, [sp, #240]",
    "mrs x10, elr_el1",
    "mrs x11, spsr_el1",
    "stp x10, x11, [sp, #256]",
    "mrs x12, esr_el1",
    "mrs x13, far_el1",
    "stp x12, x13, [sp, #272]",
    ".endm",
    ".macro kernel_entry kind",
    "sub sp, sp, #{frame}",
    "msr tpidr_el1, x0",
    "mov x0, sp",
    "tbnz x0, #{shift}, 1f",
    "lsr x0, x0, #39",
    "eor x0, x0, #{window}",
    "cbz x0, mtos_overflow_entry",
    "1:",
    "mrs x0, tpidr_el1",
    "save_rest",
    "mov x1, #\\kind",
    "b mtos_trap_common",
    ".endm",
    ".macro user_entry kind",
    "sub sp, sp, #{frame}",
    "save_rest",
    "mov x1, #\\kind",
    "b mtos_trap_common",
    ".endm",
    // Each vector only branches: a whole entry is longer than its 128 bytes.
    ".balign 2048",
    ".global mtos_vectors",
    "mtos_vectors:",
    // EL1 on SP_EL0: never used.
    ".balign 128", "b 10f",
    ".balign 128", "b 10f",
    ".balign 128", "b 10f",
    ".balign 128", "b 10f",
    // EL1 on SP_EL1.
    ".balign 128", "b 11f",
    ".balign 128", "b 12f",
    ".balign 128", "b 10f",
    ".balign 128", "b 10f",
    // EL0, AArch64.
    ".balign 128", "b 13f",
    ".balign 128", "b 14f",
    ".balign 128", "b 15f",
    ".balign 128", "b 15f",
    // EL0, AArch32: never used.
    ".balign 128", "b 15f",
    ".balign 128", "b 15f",
    ".balign 128", "b 15f",
    ".balign 128", "b 15f",
    "10:", "kernel_entry {unexpected}",
    "11:", "kernel_entry {el1_sync}",
    "12:", "kernel_entry {el1_irq}",
    "13:", "user_entry {el0_sync}",
    "14:", "user_entry {el0_irq}",
    "15:", "user_entry {unexpected}",
    "mtos_trap_common:",
    "mov x0, sp",
    "bl mtos_trap_dispatch",
    "ldp x10, x11, [sp, #256]",
    "msr elr_el1, x10",
    "msr spsr_el1, x11",
    "ldp x30, x9, [sp, #240]",
    "msr sp_el0, x9",
    "ldp x0, x1, [sp, #0]",
    "ldp x2, x3, [sp, #16]",
    "ldp x4, x5, [sp, #32]",
    "ldp x6, x7, [sp, #48]",
    "ldp x8, x9, [sp, #64]",
    "ldp x10, x11, [sp, #80]",
    "ldp x12, x13, [sp, #96]",
    "ldp x14, x15, [sp, #112]",
    "ldp x16, x17, [sp, #128]",
    "ldp x18, x19, [sp, #144]",
    "ldp x20, x21, [sp, #160]",
    "ldp x22, x23, [sp, #176]",
    "ldp x24, x25, [sp, #192]",
    "ldp x26, x27, [sp, #208]",
    "ldp x28, x29, [sp, #224]",
    "add sp, sp, #{frame}",
    "eret",
    "mtos_overflow_entry:",
    "add x0, sp, #{frame}",
    "mrs x1, elr_el1",
    "adrp x2, {stack}",
    "add x2, x2, :lo12:{stack}",
    "add x2, x2, #{stack_size}",
    "mov sp, x2",
    "bl mtos_stack_overflow",
    frame = const FRAME,
    shift = const KSTACK_SIZE.trailing_zeros(),
    window = const KSTACK_BASE >> 39,
    stack = sym OVERFLOW_STACK_MEM,
    stack_size = const OVERFLOW_STACK,
    unexpected = const UNEXPECTED,
    el1_sync = const EL1_SYNC,
    el1_irq = const EL1_IRQ,
    el0_sync = const EL0_SYNC,
    el0_irq = const EL0_IRQ,
);

unsafe extern "C" {
    fn mtos_vectors();
}

/// # Safety
/// EL1, interrupts disabled, called once on the boot CPU.
pub unsafe fn init() {
    // SAFETY: mtos_vectors is a complete, 2 KiB-aligned vector table.
    unsafe { asm!("msr vbar_el1, {}", "isb", in(reg) mtos_vectors as *const () as u64, options(nostack, preserves_flags)) };
}
