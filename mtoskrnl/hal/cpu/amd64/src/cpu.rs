// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::x86_64::__cpuid_count;
use core::arch::{asm, global_asm};

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_UNSUPPORTED, MtStatus};
use base_bootabi::HHDM_BASE;
use mtoskrnl_hal_core::{ArchKind, CpuId, FrameAlloc, HalCpuCore, Irql, PhysAddr, Prot, SpinLock, ThreadEntry, VirtAddr};

use crate::trap::{UCODE, UDATA};
use crate::{apic, paging, syscall, user};

pub const MSR_EFER: u32 = 0xC000_0080;
pub const MSR_STAR: u32 = 0xC000_0081;
pub const MSR_LSTAR: u32 = 0xC000_0082;
pub const MSR_FMASK: u32 = 0xC000_0084;
pub const MSR_FS_BASE: u32 = 0xC000_0100;
pub const MSR_GS_BASE: u32 = 0xC000_0101;
pub const MSR_KERNEL_GS_BASE: u32 = 0xC000_0102;

pub const CR4_SMEP: u64 = 1 << 20;
pub const CR4_SMAP: u64 = 1 << 21;

/// # Safety
/// The port must be one the caller is entitled to touch.
pub unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: port I/O has no memory effects; the caller vouches for the port.
    unsafe { asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// As inb.
pub unsafe fn outb(port: u16, v: u8) {
    // SAFETY: as inb.
    unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags)) };
}

/// # Safety
/// As inb.
pub unsafe fn inw(port: u16) -> u16 {
    let v: u16;
    // SAFETY: as inb.
    unsafe { asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// As inb.
pub unsafe fn outw(port: u16, v: u16) {
    // SAFETY: as inb.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack, preserves_flags)) };
}

/// # Safety
/// As inb.
pub unsafe fn inl(port: u16) -> u32 {
    let v: u32;
    // SAFETY: as inb.
    unsafe { asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// As inb.
pub unsafe fn outl(port: u16, v: u32) {
    // SAFETY: as inb.
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") v, options(nomem, nostack, preserves_flags)) };
}

// PCI configuration mechanism #1: an address written to 0xCF8 selects the
// dword 0xCFC then shows, so the pair must not interleave.
const PCI_ADDR: u16 = 0xCF8;
const PCI_DATA: u16 = 0xCFC;
static PCI: SpinLock<()> = SpinLock::new(85, Irql::Device, ());

fn pci_select(bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u16, MtStatus> {
    if dev >= 32 || func >= 8 || !matches!(width, 1 | 2 | 4) || offset % width != 0 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let a = 1 << 31 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | (offset & 0xFC) as u32;
    // SAFETY: 0xCF8 is the PC's config address port; only PCI's lock
    // holder touches it.
    unsafe { outl(PCI_ADDR, a) };
    Ok(PCI_DATA + (offset & 3) as u16)
}

/// PCI configuration space through mechanism #1, as HalPlatform's.
pub fn pci_read_cfg(bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u32, MtStatus> {
    let _g = PCI.lock();
    let port = pci_select(bus, dev, func, offset, width)?;
    // SAFETY: reading the selected config register has no memory effects.
    Ok(unsafe {
        match width {
            1 => inb(port) as u32,
            2 => inw(port) as u32,
            _ => inl(port),
        }
    })
}

/// # Safety
/// The caller must be entitled to the function.
pub unsafe fn pci_write_cfg(bus: u8, dev: u8, func: u8, offset: u8, width: u8, val: u32) -> Result<(), MtStatus> {
    let _g = PCI.lock();
    let port = pci_select(bus, dev, func, offset, width)?;
    // SAFETY: the caller is entitled to the function.
    unsafe {
        match width {
            1 => outb(port, val as u8),
            2 => outw(port, val as u16),
            _ => outl(port, val),
        }
    }
    Ok(())
}

/// # Safety
/// msr must exist on this CPU.
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: the caller guarantees the MSR exists.
    unsafe { asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags)) };
    (hi as u64) << 32 | lo as u64
}

/// # Safety
/// msr must exist and v must be a value that keeps the kernel running.
pub unsafe fn wrmsr(msr: u32, v: u64) {
    // SAFETY: the caller guarantees the write is valid.
    unsafe { asm!("wrmsr", in("ecx") msr, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack, preserves_flags)) };
}

pub fn read_cr3() -> u64 {
    let v: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// v must name a page-table hierarchy that maps the running kernel.
pub unsafe fn write_cr3(v: u64) {
    // SAFETY: the caller guarantees the new tables map the kernel.
    unsafe { asm!("mov cr3, {}", in(reg) v, options(nostack, preserves_flags)) };
}

pub fn read_cr4() -> u64 {
    let v: u64;
    // SAFETY: reading CR4 has no side effects.
    unsafe { asm!("mov {}, cr4", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// Only bits the CPU supports may be set, and the change must not break
/// the running kernel.
pub unsafe fn write_cr4(v: u64) {
    // SAFETY: the caller guarantees the bits are valid.
    unsafe { asm!("mov cr4, {}", in(reg) v, options(nostack, preserves_flags)) };
}

/// Sets FS.base for the current user thread.
///
/// # Safety
/// Only for the user thread running on this CPU.
pub unsafe fn set_fs_base(v: u64) {
    // SAFETY: IA32_FS_BASE exists on every amd64 CPU.
    unsafe { wrmsr(MSR_FS_BASE, v) };
}

pub fn has_feature(leaf: u32, reg: usize, bit: u32) -> bool {
    let r = __cpuid_count(leaf, 0);
    let v = [r.eax, r.ebx, r.ecx, r.edx][reg];
    v & 1 << bit != 0
}

// CR8 values per Irql: Device masks all device vectors (classes 3-13).
const TPR: [u64; 5] = [0, 1, 2, 13, 15];

// mtos_switch_stack(prev: *mut usize, next: usize) saves the callee-saved
// registers and RFLAGS (so each thread keeps its own IF) on the old stack.
// A fresh stack from init_stack "returns" into mtos_thread_start, which
// calls r12(r13).
global_asm!(
    ".global mtos_switch_stack",
    "mtos_switch_stack:",
    "pushfq",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rdi], rsp",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "popfq",
    "ret",
    ".global mtos_thread_start",
    "mtos_thread_start:",
    "mov rdi, r13",
    "call r12",
    "ud2",
);

// mtos_enter_user(entry, stack, a0, a1): iretq to Ring 3 with IF set and
// every other register cleared. Interrupts stay off from swapgs on, so
// nothing sees the user GS base in kernel mode.
global_asm!(
    ".global mtos_enter_user",
    "mtos_enter_user:",
    "cli",
    "swapgs",
    "push {udata}",
    "push rsi",
    "push 0x202",
    "push {ucode}",
    "push rdi",
    "mov rdi, rdx",
    "mov rsi, rcx",
    "xor eax, eax",
    "xor ebx, ebx",
    "xor ecx, ecx",
    "xor edx, edx",
    "xor ebp, ebp",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "xor r10d, r10d",
    "xor r11d, r11d",
    "xor r12d, r12d",
    "xor r13d, r13d",
    "xor r14d, r14d",
    "xor r15d, r15d",
    "iretq",
    udata = const UDATA as u64 | 3,
    ucode = const UCODE as u64 | 3,
);

unsafe extern "C" {
    fn mtos_switch_stack(prev: *mut usize, next: usize);
    fn mtos_thread_start();
    fn mtos_enter_user(entry: usize, stack: usize, a0: usize, a1: usize) -> !;
}

const RFLAGS_IF: u64 = 0x202;

pub struct Amd64;

pub static CPU: Amd64 = Amd64;

impl HalCpuCore for Amd64 {
    fn arch(&self) -> ArchKind {
        ArchKind::Amd64
    }

    fn current_cpu_id(&self) -> CpuId {
        CpuId(__cpuid_count(1, 0).ebx >> 24)
    }

    fn current_irql(&self) -> Irql {
        let v: u64;
        // SAFETY: reading CR8 has no side effects.
        unsafe { asm!("mov {}, cr8", out(reg) v, options(nomem, nostack, preserves_flags)) };
        match v {
            0 => Irql::Passive,
            1 => Irql::Apc,
            2..=12 => Irql::Dispatch,
            13 | 14 => Irql::Device,
            _ => Irql::High,
        }
    }

    unsafe fn raise_irql(&self, new_irql: Irql) -> Irql {
        let old = self.current_irql();
        // SAFETY: CR8 only masks interrupt classes; the caller restores it.
        unsafe { asm!("mov cr8, {}", in(reg) TPR[new_irql as usize], options(nomem, nostack, preserves_flags)) };
        old
    }

    unsafe fn lower_irql(&self, old_irql: Irql) {
        // SAFETY: as raise_irql.
        unsafe { asm!("mov cr8, {}", in(reg) TPR[old_irql as usize], options(nomem, nostack, preserves_flags)) };
    }

    fn halt(&self) {
        // SAFETY: hlt waits for the next interrupt and changes no state.
        unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
    }

    fn pause(&self) {
        core::hint::spin_loop();
    }

    fn flush_tlb_page(&self, va: VirtAddr) {
        // SAFETY: invalidating a TLB entry never makes a mapping more permissive.
        unsafe { asm!("invlpg [{}]", in(reg) va.0, options(nostack, preserves_flags)) };
    }

    fn flush_tlb_all(&self) {
        // SAFETY: reloading the current CR3 only flushes non-global entries.
        unsafe { write_cr3(read_cr3()) };
    }

    // amd64 caches are coherent with instruction fetch and DMA.
    fn flush_icache_range(&self, _va: VirtAddr, _len: usize) {}
    fn clean_dcache_range(&self, _va: VirtAddr, _len: usize) {}
    fn inv_dcache_range(&self, _va: VirtAddr, _len: usize) {}

    fn get_random(&self, out: &mut [u8]) -> Result<usize, MtStatus> {
        if !has_feature(1, 2, 30) {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        for chunk in out.chunks_mut(8) {
            let mut v = 0u64;
            let mut ok = 0u8;
            for _ in 0..10 {
                // SAFETY: rdrand is present (checked above) and only writes registers.
                unsafe { asm!("rdrand {}", "setc {}", out(reg) v, out(reg_byte) ok, options(nomem, nostack)) };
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

    unsafe fn port_read_u8(&self, port: u16) -> Result<u8, MtStatus> {
        // SAFETY: the caller checked the port allowlist.
        Ok(unsafe { inb(port) })
    }

    unsafe fn port_write_u8(&self, port: u16, val: u8) -> Result<(), MtStatus> {
        // SAFETY: the caller checked the port allowlist.
        unsafe { outb(port, val) };
        Ok(())
    }

    fn monotonic_ns(&self) -> u64 {
        apic::monotonic_ns()
    }

    fn request_dispatch(&self) {
        apic::self_ipi(apic::VEC_DISPATCH);
    }

    unsafe fn init_kernel_space(&self, root: PhysAddr, alloc: FrameAlloc) -> Result<(), MtStatus> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::init_kernel(root, HHDM_BASE, alloc) }
    }

    unsafe fn map_page(&self, root: PhysAddr, va: VirtAddr, pa: PhysAddr, prot: Prot, alloc: FrameAlloc) -> Result<(), MtStatus> {
        // SAFETY: forwarded from the caller.
        unsafe { paging::map_4k(root, va, pa, paging::prot_flags(prot), HHDM_BASE, alloc) }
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
        // SAFETY: the caller guarantees root_table maps the kernel half.
        unsafe { write_cr3(root_table.0) };
    }

    unsafe fn init_user_space(&self, root: PhysAddr, kernel_root: PhysAddr) {
        // SAFETY: forwarded from the caller.
        unsafe { paging::init_user(root, kernel_root, HHDM_BASE) };
    }

    unsafe fn free_user_space(&self, root: PhysAddr, free: &mut dyn FnMut(PhysAddr)) {
        // SAFETY: forwarded from the caller.
        unsafe { paging::free_user(root, HHDM_BASE, free) };
    }

    fn set_kernel_stack(&self, top: VirtAddr) {
        // SAFETY: top is a kernel stack top handed out by the memory core,
        // live as long as the thread it belongs to runs.
        unsafe { syscall::set_kernel_stack(top.0 as u64) };
    }

    unsafe fn enter_user(&self, entry: usize, stack: usize, a0: usize, a1: usize) -> ! {
        // SAFETY: forwarded from the caller; a bad entry or stack only
        // faults in Ring 3.
        unsafe { mtos_enter_user(entry, stack, a0, a1) }
    }

    unsafe fn init_stack(&self, top: VirtAddr, entry: ThreadEntry, arg: usize) -> usize {
        // Popped by mtos_switch_stack: r15 r14 r13 r12 rbx rbp rflags, ret.
        let start = mtos_thread_start as *const () as u64;
        let frame = [0, 0, arg as u64, entry as usize as u64, 0, 0, RFLAGS_IF, start];
        let sp = top.0 - size_of_val(&frame);
        // SAFETY: the caller gives a mapped, unused, 16-byte-aligned stack
        // top, so the 64 bytes below it are ours.
        unsafe { (sp as *mut [u64; 8]).write(frame) };
        sp
    }

    unsafe fn switch_stack(&self, prev: *mut usize, next: usize) {
        // SAFETY: forwarded from the caller.
        unsafe { mtos_switch_stack(prev, next) };
    }

    unsafe fn set_user_tp(&self, tp: usize) {
        // SAFETY: forwarded from the caller.
        unsafe { set_fs_base(tp as u64) };
    }

    fn copy_from_user(&self, dst: &mut [u8], user_va: VirtAddr) -> Result<(), MtStatus> {
        user::copy_from_user(dst, user_va)
    }

    fn copy_to_user(&self, user_va: VirtAddr, src: &[u8]) -> Result<(), MtStatus> {
        user::copy_to_user(user_va, src)
    }
}
