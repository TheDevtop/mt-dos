// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

use base_abi::{MTOS_ERR_IO, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_bootabi::HHDM_BASE;
use mtoskrnl_hal_core::{ArchKind, CpuId, FrameAlloc, HalCpuCore, Irql, PhysAddr, Prot, ThreadEntry, VirtAddr};

use crate::{gic, paging, user};

pub fn read_ttbr1() -> u64 {
    let v: u64;
    // SAFETY: reading TTBR1_EL1 has no side effects.
    unsafe { asm!("mrs {}, ttbr1_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn ctr() -> u64 {
    let v: u64;
    // SAFETY: reading CTR_EL0 has no side effects.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn dline() -> usize {
    4 << (ctr() >> 16 & 0xF)
}

fn iline() -> usize {
    4 << (ctr() & 0xF)
}

fn lines(va: usize, len: usize, line: usize) -> impl Iterator<Item = usize> {
    (va & !(line - 1)..va.saturating_add(len)).step_by(line)
}

// The kernel stack top enter_user drops from. Exceptions from EL0 then
// land on it: SP_EL1 is wherever EL1 left it, and every return to EL0 has
// unwound the stack to its top.
static KSTACK_TOP: AtomicUsize = AtomicUsize::new(0);

// mtos_switch_stack(prev: *mut usize, next: usize) saves the callee-saved
// registers and DAIF (so each thread keeps its own interrupt mask) on the
// old stack. A fresh stack from init_stack "returns" into
// mtos_thread_start, which calls x19(x20).
global_asm!(
    ".global mtos_switch_stack",
    "mtos_switch_stack:",
    "mrs x9, daif",
    "sub sp, sp, #112",
    "stp x19, x20, [sp, #0]",
    "stp x21, x22, [sp, #16]",
    "stp x23, x24, [sp, #32]",
    "stp x25, x26, [sp, #48]",
    "stp x27, x28, [sp, #64]",
    "stp x29, x30, [sp, #80]",
    "str x9, [sp, #96]",
    "mov x9, sp",
    "str x9, [x0]",
    "mov sp, x1",
    "ldp x19, x20, [sp, #0]",
    "ldp x21, x22, [sp, #16]",
    "ldp x23, x24, [sp, #32]",
    "ldp x25, x26, [sp, #48]",
    "ldp x27, x28, [sp, #64]",
    "ldp x29, x30, [sp, #80]",
    "ldr x9, [sp, #96]",
    "add sp, sp, #112",
    "msr daif, x9",
    "ret",
    ".global mtos_thread_start",
    "mtos_thread_start:",
    "mov x0, x20",
    "blr x19",
    "udf #0",
);

// mtos_enter_user(entry, stack, a0, a1, kstack_top): eret to EL0t with
// interrupts unmasked and every other register cleared.
global_asm!(
    ".global mtos_enter_user",
    "mtos_enter_user:",
    "msr daifset, #0xf",
    "mov sp, x4",
    "msr elr_el1, x0",
    "msr sp_el0, x1",
    "msr spsr_el1, xzr",
    "mov x0, x2",
    "mov x1, x3",
    ".irp r, 2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30",
    "mov x\\r, xzr",
    ".endr",
    "eret",
);

unsafe extern "C" {
    fn mtos_switch_stack(prev: *mut usize, next: usize);
    fn mtos_thread_start();
    fn mtos_enter_user(entry: usize, stack: usize, a0: usize, a1: usize, kstack: usize) -> !;
}

pub struct Aarch64;

pub static CPU: Aarch64 = Aarch64;

impl HalCpuCore for Aarch64 {
    fn arch(&self) -> ArchKind {
        ArchKind::Aarch64
    }

    fn current_cpu_id(&self) -> CpuId {
        let v: u64;
        // SAFETY: reading MPIDR_EL1 has no side effects.
        unsafe { asm!("mrs {}, mpidr_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
        CpuId(v as u32 & 0xFF)
    }

    fn current_irql(&self) -> Irql {
        gic::irql()
    }

    unsafe fn raise_irql(&self, new_irql: Irql) -> Irql {
        let old = gic::irql();
        gic::set_irql(new_irql);
        old
    }

    unsafe fn lower_irql(&self, old_irql: Irql) {
        gic::set_irql(old_irql);
    }

    fn halt(&self) {
        // SAFETY: wfi waits for the next interrupt and changes no state.
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }

    fn pause(&self) {
        core::hint::spin_loop();
    }

    fn flush_tlb_page(&self, va: VirtAddr) {
        let page = (va.0 >> 12) as u64 & 0xFFF_FFFF_FFFF;
        // SAFETY: invalidating TLB entries never makes a mapping more permissive.
        unsafe { asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) page, options(nostack, preserves_flags)) };
    }

    fn flush_tlb_all(&self) {
        // SAFETY: as flush_tlb_page.
        unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack, preserves_flags)) };
    }

    fn flush_icache_range(&self, va: VirtAddr, len: usize) {
        for a in lines(va.0, len, dline()) {
            // SAFETY: cleaning a line to the point of unification never
            // changes memory contents.
            unsafe { asm!("dc cvau, {}", in(reg) a, options(nostack, preserves_flags)) };
        }
        // SAFETY: a barrier only orders the cleans.
        unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
        for a in lines(va.0, len, iline()) {
            // SAFETY: invalidating instruction cache lines is always safe.
            unsafe { asm!("ic ivau, {}", in(reg) a, options(nostack, preserves_flags)) };
        }
        // SAFETY: barriers only order the invalidations.
        unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
    }

    fn clean_dcache_range(&self, va: VirtAddr, len: usize) {
        for a in lines(va.0, len, dline()) {
            // SAFETY: cleaning a line never changes memory contents.
            unsafe { asm!("dc cvac, {}", in(reg) a, options(nostack, preserves_flags)) };
        }
        // SAFETY: a barrier only orders the cleans.
        unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
    }

    fn inv_dcache_range(&self, va: VirtAddr, len: usize) {
        for a in lines(va.0, len, dline()) {
            // SAFETY: the caller owns the range and wants the device's view
            // of it; any line sharing its ends must be clean already.
            unsafe { asm!("dc ivac, {}", in(reg) a, options(nostack, preserves_flags)) };
        }
        // SAFETY: a barrier only orders the invalidations.
        unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
    }

    fn get_random(&self, out: &mut [u8]) -> Result<usize, MtStatus> {
        let isar0: u64;
        // SAFETY: reading an ID register has no side effects.
        unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack, preserves_flags)) };
        if isar0 >> 60 == 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        for chunk in out.chunks_mut(8) {
            let mut v = 0u64;
            let mut ok = 0u64;
            for _ in 0..10 {
                // SAFETY: RNDR (s3_3_c2_c4_0) is present (checked above) and
                // only writes registers; NZCV.Z is set on failure.
                unsafe { asm!("mrs {}, s3_3_c2_c4_0", "cset {}, ne", out(reg) v, out(reg) ok, options(nomem, nostack)) };
                if ok != 0 {
                    break;
                }
            }
            if ok == 0 {
                return Err(MTOS_ERR_IO);
            }
            chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]);
        }
        Ok(out.len())
    }

    unsafe fn port_read_u8(&self, _port: u16) -> Result<u8, MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }

    unsafe fn port_write_u8(&self, _port: u16, _val: u8) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }

    fn pci_read_cfg(&self, _bus: u8, _dev: u8, _func: u8, _offset: u8, _width: u8) -> Result<u32, MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }

    unsafe fn pci_write_cfg(&self, _bus: u8, _dev: u8, _func: u8, _offset: u8, _width: u8, _val: u32) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }

    fn monotonic_ns(&self) -> u64 {
        gic::monotonic_ns()
    }

    fn request_dispatch(&self) {
        gic::send_dispatch();
    }

    unsafe fn init_kernel_space(&self, root: PhysAddr, _alloc: FrameAlloc) -> Result<(), MtStatus> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::init_kernel(root, HHDM_BASE) };
        Ok(())
    }

    unsafe fn map_page(&self, root: PhysAddr, va: VirtAddr, pa: PhysAddr, prot: Prot, alloc: FrameAlloc) -> Result<(), MtStatus> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::map_4k(root, va, pa, paging::prot_flags(prot), HHDM_BASE, alloc)? };
        // Code written through the HHDM must reach the instruction side
        // before it runs here.
        if prot.exec {
            self.flush_icache_range(VirtAddr((HHDM_BASE + pa.0) as usize), 4096);
        }
        Ok(())
    }

    unsafe fn unmap_page(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::unmap_4k(root, va, HHDM_BASE) }
    }

    unsafe fn translate(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::translate(root, va, HHDM_BASE) }
    }

    unsafe fn switch_address_space(&self, root_table: PhysAddr) {
        // Every space runs as ASID 0, so its non-global (user) entries go.
        // SAFETY: TTBR0 only holds the user half; the kernel stays in TTBR1.
        unsafe {
            asm!(
                "msr ttbr0_el1, {}",
                "isb",
                "tlbi aside1is, xzr",
                "dsb ish",
                "isb",
                in(reg) root_table.0,
                options(nostack, preserves_flags),
            )
        };
    }

    // The kernel half lives in TTBR1: a user root starts empty.
    unsafe fn init_user_space(&self, _root: PhysAddr, _kernel_root: PhysAddr) {}

    unsafe fn free_user_space(&self, root: PhysAddr, free: &mut dyn FnMut(PhysAddr)) {
        // SAFETY: forwarded from the caller.
        unsafe { paging::free_user(root, HHDM_BASE, free) };
    }

    fn set_kernel_stack(&self, top: VirtAddr) {
        KSTACK_TOP.store(top.0, Ordering::Relaxed);
    }

    unsafe fn enter_user(&self, entry: usize, stack: usize, a0: usize, a1: usize) -> ! {
        // SAFETY: forwarded from the caller; a bad entry or stack only
        // faults in EL0.
        unsafe { mtos_enter_user(entry, stack, a0, a1, KSTACK_TOP.load(Ordering::Relaxed)) }
    }

    unsafe fn init_stack(&self, top: VirtAddr, entry: ThreadEntry, arg: usize) -> usize {
        // Popped by mtos_switch_stack: x19-x30, DAIF (all unmasked), pad.
        let start = mtos_thread_start as *const () as u64;
        let mut frame = [0u64; 14];
        frame[0] = entry as usize as u64;
        frame[1] = arg as u64;
        frame[11] = start;
        let sp = top.0 - size_of_val(&frame);
        // SAFETY: the caller gives a mapped, unused, 16-byte-aligned stack
        // top, so the 112 bytes below it are ours.
        unsafe { (sp as *mut [u64; 14]).write(frame) };
        sp
    }

    unsafe fn switch_stack(&self, prev: *mut usize, next: usize) {
        // SAFETY: forwarded from the caller.
        unsafe { mtos_switch_stack(prev, next) };
    }

    unsafe fn set_user_tp(&self, tp: usize) {
        // SAFETY: TPIDR_EL0 is the user thread pointer; the caller owns it.
        unsafe { asm!("msr tpidr_el0, {}", in(reg) tp, options(nomem, nostack, preserves_flags)) };
    }

    fn copy_from_user(&self, dst: &mut [u8], user_va: VirtAddr) -> Result<(), MtStatus> {
        user::copy_from_user(dst, user_va)
    }

    fn copy_to_user(&self, user_va: VirtAddr, src: &[u8]) -> Result<(), MtStatus> {
        user::copy_to_user(user_va, src)
    }
}
