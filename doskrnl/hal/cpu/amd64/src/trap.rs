// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::apic::{self, VEC_SPURIOUS};
use crate::user;

pub const KCODE: u16 = 0x08;
pub const KDATA: u16 = 0x10;
pub const UDATA: u16 = 0x20;
pub const UCODE: u16 = 0x28;
const TSS_SEL: u16 = 0x30;
// SYSRET needs user data right below user code64.
const _: () = assert!(UDATA + 8 == UCODE);
const DF_STACK: usize = 16 * 1024;

/// Register state saved by the exception stubs, lowest address first.
#[repr(C)]
#[derive(Debug)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

#[repr(C, packed)]
pub(crate) struct Tss {
    _r0: u32,
    pub(crate) rsp: [u64; 3],
    _r1: u64,
    ist: [u64; 7],
    _r2: u64,
    _r3: u16,
    iomap: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    off_lo: u16,
    sel: u16,
    ist: u8,
    attr: u8,
    off_mid: u16,
    off_hi: u32,
    _zero: u32,
}

#[repr(C, align(16))]
struct Stack([u8; DF_STACK]);

static mut GDT: [u64; 8] = [
    0,
    0x00AF_9A00_0000_FFFF, // kernel code
    0x00CF_9200_0000_FFFF, // kernel data
    0x00CF_FA00_0000_FFFF, // user code32, only so SYSRET's layout holds
    0x00CF_F200_0000_FFFF, // user data
    0x00AF_FA00_0000_FFFF, // user code64
    0,
    0, // TSS, filled at init
];
pub(crate) static mut TSS: Tss = Tss { _r0: 0, rsp: [0; 3], _r1: 0, ist: [0; 7], _r2: 0, _r3: 0, iomap: 104 };
static mut IDT: [Gate; 256] = [Gate { off_lo: 0, sel: 0, ist: 0, attr: 0, off_mid: 0, off_hi: 0, _zero: 0 }; 256];
static mut DF_STACK_MEM: Stack = Stack([0; DF_STACK]);

static HANDLER: AtomicUsize = AtomicUsize::new(0);
static IRQ_HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Routes every exception the HAL does not fix up itself.
pub fn set_trap_handler(f: fn(&mut TrapFrame)) {
    HANDLER.store(f as usize, Ordering::Release);
}

/// Routes interrupt vectors 32-254, called after the EOI with interrupts
/// disabled, with whether Ring 3 was interrupted. The handler may switch
/// threads.
pub fn set_irq_handler(f: fn(u8, bool)) {
    IRQ_HANDLER.store(f as usize, Ordering::Release);
}

pub fn read_cr2() -> u64 {
    let v: u64;
    // SAFETY: reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

#[unsafe(no_mangle)]
extern "C" fn mtdos_trap_dispatch(f: &mut TrapFrame) {
    if f.vector >= 32 {
        if f.vector == VEC_SPURIOUS as u64 {
            return;
        }
        apic::eoi();
        let h = IRQ_HANDLER.load(Ordering::Acquire);
        if h != 0 {
            // SAFETY: IRQ_HANDLER only ever holds a fn(u8, bool) stored by
            // set_irq_handler.
            let h: fn(u8, bool) = unsafe { core::mem::transmute(h) };
            h(f.vector as u8, f.cs & 3 != 0);
        }
        return;
    }
    if f.vector == 14 && user::fixup(f) {
        return;
    }
    let h = HANDLER.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: HANDLER only ever holds a fn(&mut TrapFrame) stored by
        // set_trap_handler.
        let h: fn(&mut TrapFrame) = unsafe { core::mem::transmute(h) };
        h(f);
        return;
    }
    loop {
        // SAFETY: halting with interrupts masked parks the CPU for good.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

// One 16-byte stub per vector 0-255, so stub v sits at
// mtdos_trap_stubs + 16 * v. Vectors 8, 10-14, 17, 21, 29 and 30 push an
// error code; the others push a zero in its place.
global_asm!(
    ".balign 16",
    ".global mtdos_trap_stubs",
    "mtdos_trap_stubs:",
    ".set v, 0",
    ".rept 256",
    ".balign 16",
    ".if !(v == 8 || (v >= 10 && v <= 14) || v == 17 || v == 21 || v == 29 || v == 30)",
    "push 0",
    ".endif",
    "push v",
    "jmp mtdos_trap_common",
    ".set v, v + 1",
    ".endr",
    // Kernel code always runs with the kernel GS base: swap it in when
    // trapping from Ring 3 (cs at rsp+24) and back out on the way home.
    "mtdos_trap_common:",
    "cld",
    "test qword ptr [rsp + 24], 3",
    "jz 1f",
    "swapgs",
    "1:",
    "push rax", "push rbx", "push rcx", "push rdx", "push rsi", "push rdi", "push rbp",
    "push r8", "push r9", "push r10", "push r11", "push r12", "push r13", "push r14", "push r15",
    "mov rdi, rsp",
    "call mtdos_trap_dispatch",
    "pop r15", "pop r14", "pop r13", "pop r12", "pop r11", "pop r10", "pop r9", "pop r8",
    "pop rbp", "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rbx", "pop rax",
    "test qword ptr [rsp + 24], 3",
    "jz 2f",
    "swapgs",
    "2:",
    "add rsp, 16",
    "iretq",
);

unsafe extern "C" {
    fn mtdos_trap_stubs();
}

#[repr(C, packed)]
struct Dtr {
    limit: u16,
    base: u64,
}

/// # Safety
/// Ring 0, interrupts disabled, called once on the boot CPU.
pub unsafe fn init() {
    let stubs = mtdos_trap_stubs as *const () as u64;
    // SAFETY: init runs once before any other user of these statics, with
    // interrupts disabled, so nothing else can observe them half-written.
    unsafe {
        let tss = &raw mut TSS;
        (*tss).ist[0] = (&raw mut DF_STACK_MEM) as u64 + DF_STACK as u64;
        let base = tss as u64;
        let limit = (size_of::<Tss>() - 1) as u64;
        let gdt = &raw mut GDT;
        (*gdt)[6] = limit & 0xFFFF | (base & 0xFF_FFFF) << 16 | 0x89 << 40 | (base >> 24 & 0xFF) << 56;
        (*gdt)[7] = base >> 32;

        let idt = &raw mut IDT;
        for v in 0..256 {
            let h = stubs + 16 * v as u64;
            (*idt)[v] = Gate {
                off_lo: h as u16,
                sel: KCODE,
                ist: if v == 8 { 1 } else { 0 },
                attr: 0x8E,
                off_mid: (h >> 16) as u16,
                off_hi: (h >> 32) as u32,
                _zero: 0,
            };
        }

        let g = Dtr { limit: (size_of::<[u64; 8]>() - 1) as u16, base: gdt as u64 };
        let i = Dtr { limit: (size_of::<[Gate; 256]>() - 1) as u16, base: idt as u64 };
        asm!(
            "lgdt [{g}]",
            "push {kcode}",
            "lea {t}, [rip + 2f]",
            "push {t}",
            "retfq",
            "2:",
            "mov {t:e}, {kdata}",
            "mov ds, {t:e}",
            "mov es, {t:e}",
            "mov ss, {t:e}",
            "xor {t:e}, {t:e}",
            "mov fs, {t:e}",
            "mov gs, {t:e}",
            "mov {t:e}, {tss}",
            "ltr {t:x}",
            "lidt [{i}]",
            g = in(reg) &g,
            i = in(reg) &i,
            kcode = const KCODE as u64,
            kdata = const KDATA as u32,
            tss = const TSS_SEL as u32,
            t = out(reg) _,
        );
    }
}
