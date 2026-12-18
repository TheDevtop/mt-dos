// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::global_asm;
use core::sync::atomic::{AtomicUsize, Ordering};

use doskrnl_hal_core::USER_VA_END;

use crate::cpu::{MSR_EFER, MSR_FMASK, MSR_GS_BASE, MSR_KERNEL_GS_BASE, MSR_LSTAR, MSR_STAR, rdmsr, wrmsr};
use crate::trap::{KCODE, UDATA};

/// User registers at SYSCALL entry, lowest address first. rax carries the
/// syscall number in and the DosStatus out; rdi, rsi, rdx, r10, r8, r9 are
/// the arguments.
#[repr(C)]
#[derive(Debug)]
pub struct SyscallFrame {
    pub r9: u64,
    pub r8: u64,
    pub r10: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rax: u64,
    pub rip: u64,
    pub rflags: u64,
    pub rsp: u64,
}

// GS-relative scratch for the boot CPU: [0] kernel stack top, [8] user rsp.
#[repr(C)]
struct CpuLocal {
    kernel_rsp: u64,
    user_rsp: u64,
}

static mut CPU0: CpuLocal = CpuLocal { kernel_rsp: 0, user_rsp: 0 };
static HANDLER: AtomicUsize = AtomicUsize::new(0);

// IF, TF, DF and AC are cleared on entry.
const FMASK: u64 = 1 << 9 | 1 << 8 | 1 << 10 | 1 << 18;

global_asm!(
    ".global mtdos_syscall_entry",
    "mtdos_syscall_entry:",
    "swapgs",
    "mov gs:[8], rsp",
    "mov rsp, gs:[0]",
    "push qword ptr gs:[8]",
    "push r11",
    "push rcx",
    "push rax",
    "push rdi",
    "push rsi",
    "push rdx",
    "push r10",
    "push r8",
    "push r9",
    "mov rdi, rsp",
    // Interrupts may come while the kernel handles the call; they must be
    // off again before GS and the stack go back to the user's.
    "sti",
    "call mtdos_syscall_dispatch",
    "cli",
    "pop r9",
    "pop r8",
    "pop r10",
    "pop rdx",
    "pop rsi",
    "pop rdi",
    "pop rax",
    "pop rcx",
    "pop r11",
    "pop rsp",
    "swapgs",
    "sysretq",
);

unsafe extern "C" {
    fn mtdos_syscall_entry();
}

pub fn set_syscall_handler(f: fn(&mut SyscallFrame)) {
    HANDLER.store(f as usize, Ordering::Release);
}

/// Sets the stack SYSCALL and Ring 3 interrupts switch to on this CPU.
///
/// # Safety
/// rsp must be the 16-byte-aligned top of a mapped kernel stack that stays
/// valid while user code can trap.
pub unsafe fn set_kernel_stack(rsp: u64) {
    // SAFETY: CPU0 and TSS.rsp0 are only read by the CPU on entry from Ring
    // 3, which cannot happen while this (single) CPU runs kernel code.
    unsafe {
        (*(&raw mut CPU0)).kernel_rsp = rsp;
        (*(&raw mut crate::trap::TSS)).rsp[0] = rsp;
    }
}

#[unsafe(no_mangle)]
extern "C" fn mtdos_syscall_dispatch(f: &mut SyscallFrame) {
    let h = HANDLER.load(Ordering::Acquire);
    if h == 0 {
        f.rax = base_abi::DOS_ERR_UNSUPPORTED as u64;
    } else {
        // SAFETY: HANDLER only ever holds a fn(&mut SyscallFrame) stored by
        // set_syscall_handler.
        let h: fn(&mut SyscallFrame) = unsafe { core::mem::transmute(h) };
        h(f);
    }
    // SYSRET to a non-canonical rip would fault in Ring 0; send the thread
    // to a guaranteed user-mode fault instead.
    if f.rip >= USER_VA_END as u64 {
        f.rip = 0;
    }
}

/// # Safety
/// Ring 0, called once from crate::init after the GDT is loaded.
pub unsafe fn init() {
    // SYSRET loads CS from STAR[63:48] + 16 and SS from STAR[63:48] + 8.
    let sysret_base = (UDATA - 8) as u64 | 3;
    // SAFETY: these MSRs exist on every amd64 CPU, and the selectors match
    // the GDT installed by trap::init.
    unsafe {
        // The kernel runs with its GS base live; the user's (0) waits in
        // KERNEL_GS_BASE until swapgs on the way out.
        wrmsr(MSR_GS_BASE, (&raw mut CPU0) as u64);
        wrmsr(MSR_KERNEL_GS_BASE, 0);
        wrmsr(MSR_STAR, sysret_base << 48 | (KCODE as u64) << 32);
        wrmsr(MSR_LSTAR, mtdos_syscall_entry as *const () as u64);
        wrmsr(MSR_FMASK, FMASK);
        wrmsr(MSR_EFER, rdmsr(MSR_EFER) | 1);
    }
}
