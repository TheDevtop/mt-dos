// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_abi::DosStatus;
use base_bootabi::{BootInfo, BootMemoryRegion};

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(pub u64);

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VirtAddr(pub usize);

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuId(pub u32);

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Irql {
    Passive = 0,
    Apc = 1,
    Dispatch = 2,
    Device = 3,
    High = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchKind {
    Amd64,
    Aarch64,
}

/// End of the user half: user pointers must lie entirely below this.
pub const USER_VA_END: usize = 0x0000_8000_0000_0000;

/// True if [va, va+len) lies in the lower (user) half.
pub fn user_range_ok(va: VirtAddr, len: usize) -> bool {
    matches!(va.0.checked_add(len), Some(end) if end <= USER_VA_END)
}

/// Object-safe subset usable behind `&dyn HalCpuCore`.
pub trait HalCpuCore: Sync {
    fn arch(&self) -> ArchKind;
    fn current_cpu_id(&self) -> CpuId;
    fn current_irql(&self) -> Irql;
    /// # Safety
    /// The caller must restore the returned Irql with lower_irql, in LIFO
    /// order, on the same CPU.
    unsafe fn raise_irql(&self, new_irql: Irql) -> Irql;
    /// # Safety
    /// old_irql must be the value returned by the paired raise_irql on this CPU.
    unsafe fn lower_irql(&self, old_irql: Irql);
    fn halt(&self);
    fn pause(&self);
    fn flush_tlb_page(&self, va: VirtAddr);
    fn flush_tlb_all(&self);
    fn flush_icache_range(&self, va: VirtAddr, len: usize);
    fn clean_dcache_range(&self, va: VirtAddr, len: usize);
    fn inv_dcache_range(&self, va: VirtAddr, len: usize);
    fn get_random(&self, out: &mut [u8]) -> Result<usize, DosStatus>;
    /// Returns DOS_ERR_UNSUPPORTED where the architecture has no port I/O.
    ///
    /// # Safety
    /// The caller must have checked that port belongs to the requester's
    /// allowlist.
    unsafe fn port_read_u8(&self, port: u16) -> Result<u8, DosStatus>;
    /// # Safety
    /// As port_read_u8.
    unsafe fn port_write_u8(&self, port: u16, val: u8) -> Result<(), DosStatus>;
}

/// Full zero-cost static trait wired in doskrnl-ex and doskrnl-ke-ts.
pub trait HalCpu: HalCpuCore {
    type Context;
    /// # Safety
    /// root_table must be a valid, aligned page-table hierarchy that maps the
    /// kernel half.
    unsafe fn switch_address_space(&self, root_table: PhysAddr);
    /// # Safety
    /// prev and next must be valid, uniquely borrowed context frames, and the
    /// caller must be at Irql::Dispatch.
    unsafe fn context_switch(&self, prev: *mut Self::Context, next: *const Self::Context);
    /// Sets the thread pointer (amd64 FS.base, aarch64 TPIDR_EL0).
    ///
    /// # Safety
    /// Only for the user thread currently executing on this CPU.
    unsafe fn set_user_tp(&self, tp: usize);
    /// Copies from user memory. The range must lie in the lower half; access
    /// is bracketed by SMAP/PAN and faults return DOS_ERR_ACCESS.
    fn copy_from_user(&self, dst: &mut [u8], user_va: VirtAddr) -> Result<(), DosStatus>;
    fn copy_to_user(&self, user_va: VirtAddr, src: &[u8]) -> Result<(), DosStatus>;
}

/// The earliest console: polled, lock-free, usable from any IRQL.
pub trait EarlyConsole: Sync {
    fn write_byte(&self, b: u8);
    fn try_read_byte(&self) -> Option<u8>;

    fn write(&self, s: &[u8]) {
        for &b in s {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaConstraints {
    pub max_phys: u64,
    pub coherent: bool,
}

pub trait HalPlatform: Sync {
    fn early_console(&self) -> &dyn EarlyConsole;
    fn dma_constraints(&self) -> DmaConstraints;
    /// # Safety
    /// [phys, phys+len) must be device memory not mapped elsewhere with
    /// conflicting attributes.
    unsafe fn map_mmio(&self, phys: PhysAddr, len: usize) -> Result<VirtAddr, DosStatus>;
    fn power_off(&self) -> !;
    fn reboot(&self) -> !;
}

/// Where a legacy ISA IRQ really arrives (ACPI MADT interrupt source
/// overrides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqRoute {
    pub gsi: u32,
    pub active_low: bool,
    pub level: bool,
}

pub trait HalFirmware: Sync {
    fn boot_info(&self) -> &BootInfo;
    fn memory_map(&self) -> &[BootMemoryRegion];
    fn isa_irq_route(&self, irq: u8) -> Option<IrqRoute>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_range() {
        assert!(user_range_ok(VirtAddr(0x1000), 16));
        assert!(user_range_ok(VirtAddr(USER_VA_END - 16), 16));
        assert!(!user_range_ok(VirtAddr(USER_VA_END - 15), 16));
        assert!(!user_range_ok(VirtAddr(usize::MAX), 2));
    }
}
