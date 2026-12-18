// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::asm;
use core::arch::x86_64::__cpuid_count;

use base_abi::{DOS_ERR_IO, DOS_ERR_UNSUPPORTED, DosStatus};
use doskrnl_hal_core::{ArchKind, CpuId, HalCpuCore, Irql, VirtAddr};

pub const MSR_EFER: u32 = 0xC000_0080;
pub const MSR_STAR: u32 = 0xC000_0081;
pub const MSR_LSTAR: u32 = 0xC000_0082;
pub const MSR_FMASK: u32 = 0xC000_0084;
pub const MSR_FS_BASE: u32 = 0xC000_0100;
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

    fn get_random(&self, out: &mut [u8]) -> Result<usize, DosStatus> {
        if !has_feature(1, 2, 30) {
            return Err(DOS_ERR_UNSUPPORTED);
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
                return Err(DOS_ERR_IO);
            }
            chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]);
        }
        Ok(out.len())
    }

    unsafe fn port_read_u8(&self, port: u16) -> Result<u8, DosStatus> {
        // SAFETY: the caller checked the port allowlist.
        Ok(unsafe { inb(port) })
    }

    unsafe fn port_write_u8(&self, port: u16, val: u8) -> Result<(), DosStatus> {
        // SAFETY: the caller checked the port allowlist.
        unsafe { outb(port, val) };
        Ok(())
    }
}
