// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use base_abi::MtStatus;
use base_bootabi::{BootInfo, BootMemoryRegion};

mod lock;

pub use lock::{MAX_CPUS, SpinGuard, SpinLock};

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

/// Kernel thread stacks: KSTACK_SIZE bytes at the top of each KSTACK_SLOT,
/// the rest of the slot an unmapped guard. The window sits at the top of
/// MMIO_BASE's range, so MMIO is limited to physical addresses below 63 TiB.
/// Debug builds get twice the stack, as the boot stack does: a syscall
/// served by a driver that calls another driver nests several multi-KiB
/// unoptimized message decodes on it.
pub const KSTACK_BASE: usize = 0xFFFF_FF00_0000_0000;
pub const KSTACK_SLOT: usize = 2 * KSTACK_SIZE;
#[cfg(debug_assertions)]
pub const KSTACK_SIZE: usize = 32 * 1024;
#[cfg(not(debug_assertions))]
pub const KSTACK_SIZE: usize = 16 * 1024;
pub const KSTACK_SLOTS: usize = (1 << 39) / KSTACK_SLOT;

/// sys-*.sys images, each between unmapped guard pages: the 512 GiB just
/// below the stacks, so MMIO is limited to physical addresses below 62.5 TiB.
pub const SYS_BASE: usize = KSTACK_BASE - SYS_SIZE;
pub const SYS_SIZE: usize = 1 << 39;

/// Page protection, mapped by each architecture to its own PTE bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prot {
    pub write: bool,
    pub exec: bool,
    pub user: bool,
    pub device: bool,
}

/// Supplies zeroed, HHDM-mapped page-table pages.
pub type FrameAlloc<'a> = &'a mut dyn FnMut() -> Option<PhysAddr>;

/// Entry of a kernel thread, called on its fresh stack by switch_stack.
pub type ThreadEntry = extern "C" fn(arg: usize) -> !;

/// The CPU, object-safe so portable crates reach it through cpu().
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
    fn get_random(&self, out: &mut [u8]) -> Result<usize, MtStatus>;
    /// Returns MTOS_ERR_UNSUPPORTED where the architecture has no port I/O.
    ///
    /// # Safety
    /// The caller must have checked that port belongs to the requester's
    /// allowlist.
    unsafe fn port_read_u8(&self, port: u16) -> Result<u8, MtStatus>;
    /// # Safety
    /// As port_read_u8.
    unsafe fn port_write_u8(&self, port: u16, val: u8) -> Result<(), MtStatus>;

    /// Nanoseconds since the clock was calibrated; 0 before that.
    fn monotonic_ns(&self) -> u64;
    /// Asks for a dispatch interrupt on this CPU, delivered once its IRQL
    /// drops below Dispatch.
    fn request_dispatch(&self);

    /// Drops every lower-half mapping from the boot root and gives every
    /// upper-half top-level slot a table, so address spaces can share the
    /// kernel half by copying it once.
    ///
    /// # Safety
    /// root must be the running kernel root, and nothing may still run
    /// from lower-half addresses.
    unsafe fn init_kernel_space(&self, root: PhysAddr, alloc: FrameAlloc) -> Result<(), MtStatus>;
    /// Maps one 4 KiB page; fails with MTOS_ERR_EXISTS if va is mapped.
    ///
    /// # Safety
    /// root must be a valid hierarchy with its tables in the HHDM, and the
    /// mapping must not alias memory in a way that breaks the kernel.
    unsafe fn map_page(&self, root: PhysAddr, va: VirtAddr, pa: PhysAddr, prot: Prot, alloc: FrameAlloc) -> Result<(), MtStatus>;
    /// Unmaps one 4 KiB page and returns its frame. The caller flushes the TLB.
    ///
    /// # Safety
    /// As map_page; nothing may still use the page.
    unsafe fn unmap_page(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr>;
    /// # Safety
    /// root must be a valid hierarchy with its tables in the HHDM.
    unsafe fn translate(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr>;
    /// # Safety
    /// root_table must be a valid, aligned page-table hierarchy that maps the
    /// kernel half.
    unsafe fn switch_address_space(&self, root_table: PhysAddr);
    /// Makes the fresh, zeroed root share kernel_root's kernel half.
    ///
    /// # Safety
    /// root must be a zeroed page-table page nobody else uses, kernel_root
    /// the root init_kernel_space prepared.
    unsafe fn init_user_space(&self, root: PhysAddr, kernel_root: PhysAddr);
    /// Hands every lower-half table page of root (not the root, not the
    /// mapped frames) to free.
    ///
    /// # Safety
    /// root must come from init_user_space and be in use by no CPU.
    unsafe fn free_user_space(&self, root: PhysAddr, free: &mut dyn FnMut(PhysAddr));

    /// Lays out a fresh kernel stack so that the first switch_stack to the
    /// returned stack pointer calls entry(arg) with interrupts enabled.
    ///
    /// # Safety
    /// top must be the 16-byte-aligned top of a mapped, unused kernel stack.
    unsafe fn init_stack(&self, top: VirtAddr, entry: ThreadEntry, arg: usize) -> usize;
    /// Saves the running thread's registers on its stack, stores its stack
    /// pointer in *prev and resumes the thread saved at next.
    ///
    /// # Safety
    /// prev must be valid for writes; next must come from init_stack or an
    /// earlier switch_stack and not be running. The caller is at
    /// Irql::Dispatch and holds no spinlock.
    unsafe fn switch_stack(&self, prev: *mut usize, next: usize);

    /// The kernel stack this CPU switches to when Ring 3 traps or calls.
    fn set_kernel_stack(&self, top: VirtAddr);
    /// Drops to user mode at entry with stack pointer stack and the first
    /// two argument registers set to a0 and a1, interrupts enabled.
    ///
    /// # Safety
    /// The current address space must be the thread's user space, and the
    /// kernel stack set for this thread.
    unsafe fn enter_user(&self, entry: usize, stack: usize, a0: usize, a1: usize) -> !;

    /// Sets the thread pointer (amd64 FS.base, aarch64 TPIDR_EL0).
    ///
    /// # Safety
    /// Only for the user thread currently executing on this CPU.
    unsafe fn set_user_tp(&self, tp: usize);
    /// Copies from user memory. The range must lie in the lower half; access
    /// is bracketed by SMAP/PAN and faults return MTOS_ERR_ACCESS.
    fn copy_from_user(&self, dst: &mut [u8], user_va: VirtAddr) -> Result<(), MtStatus>;
    fn copy_to_user(&self, user_va: VirtAddr, src: &[u8]) -> Result<(), MtStatus>;
}

/// What trapped, as far as the kernel above the HAL cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapKind {
    PageFault,
    /// amd64 only: a fault while delivering a fault, such as a kernel
    /// stack overflow pushing its #PF frame into the guard.
    DoubleFault,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Trap {
    pub kind: TrapKind,
    /// amd64: the vector; aarch64: ESR_EL1.EC.
    pub code: u64,
    /// amd64: the error code; aarch64: ESR_EL1.
    pub info: u64,
    pub pc: usize,
    /// The faulting address (CR2, FAR_EL1), or 0.
    pub addr: usize,
    pub from_user: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Irq {
    Timer,
    Dispatch,
    /// The driver interrupt slot.
    Device(usize),
}

/// The kernel's entry points, registered once by mtoskrnl-ex. trap and
/// irq run with interrupts disabled and may switch threads; syscall runs
/// with them enabled.
pub trait HalHandlers: Sync {
    /// Every exception the HAL does not fix up itself; returning resumes
    /// the trapped code.
    fn trap(&self, t: &Trap);
    fn irq(&self, irq: Irq, from_user: bool);
    /// Call nr with its six argument registers; returns the status register.
    fn syscall(&self, nr: u32, a: [usize; 6]) -> usize;
}

static CPU: AtomicPtr<&'static dyn HalCpuCore> = AtomicPtr::new(ptr::null_mut());
static HANDLERS: AtomicPtr<&'static dyn HalHandlers> = AtomicPtr::new(ptr::null_mut());

/// Registers the kernel's entry points for the architecture's trap code.
pub fn set_handlers(h: &'static &'static dyn HalHandlers) {
    HANDLERS.store(ptr::from_ref(h).cast_mut(), Ordering::Release);
}

pub fn handlers() -> Option<&'static dyn HalHandlers> {
    let p = HANDLERS.load(Ordering::Acquire);
    // SAFETY: HANDLERS only ever holds a pointer made from a &'static by
    // set_handlers.
    (!p.is_null()).then(|| unsafe { *p })
}

/// Registers the CPU for cpu(); mtoskrnl-ex calls it first thing.
pub fn set_cpu(c: &'static &'static dyn HalCpuCore) {
    CPU.store(ptr::from_ref(c).cast_mut(), Ordering::Release);
}

pub fn cpu() -> &'static dyn HalCpuCore {
    let p = CPU.load(Ordering::Acquire);
    assert!(!p.is_null(), "hal: no cpu registered");
    // SAFETY: CPU only ever holds a pointer made from a &'static by set_cpu.
    unsafe { *p }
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

/// An enabled device-tree node that has a compatible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DtDevice {
    /// Its absolute path, e.g. "/soc/serial@7e215040".
    pub path: String,
    /// Most specific first.
    pub compatible: Vec<String>,
    /// CPU-physical address and length of each reg window that reaches
    /// the CPU's address space.
    pub reg: Vec<(u64, u64)>,
    /// Those of its interrupts that go to the GIC.
    pub interrupts: Vec<DtIrq>,
    /// Its local-mac-address, as the firmware filled it in.
    pub mac: Option<[u8; 6]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DtIrq {
    /// The GIC INTID: an SPI's number + 32, a PPI's + 16.
    pub intid: u32,
    /// The trigger: 1 edge rising, 2 edge falling, 4 level high, 8 level
    /// low.
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaConstraints {
    pub max_phys: u64,
    pub coherent: bool,
}

/// The board around the CPU, object-safe and registered once like the CPU.
pub trait HalPlatform: Sync {
    /// What every DMA buffer must satisfy; max_phys is exclusive.
    fn dma_constraints(&self) -> DmaConstraints;
    /// PCI configuration space of bus:dev.func: width 1, 2 or 4 bytes at
    /// an offset below 256 aligned to width; all ones where no function
    /// answers. MTOS_ERR_UNSUPPORTED where the platform has no PCI.
    fn pci_read_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8) -> Result<u32, MtStatus>;
    /// # Safety
    /// Config writes reprogram the device (BARs, bus mastering): the
    /// caller must be entitled to the function.
    unsafe fn pci_write_cfg(&self, bus: u8, dev: u8, func: u8, offset: u8, width: u8, val: u32) -> Result<(), MtStatus>;
    /// Where the CPU sees PCI memory address a (a BAR's); None outside
    /// the windows the platform forwards.
    fn pci_mem_phys(&self, a: u64) -> Option<u64>;
    fn power_off(&self) -> !;
    fn reboot(&self) -> !;
}

static PLATFORM: AtomicPtr<&'static dyn HalPlatform> = AtomicPtr::new(ptr::null_mut());

/// Registers the platform for platform(); the HAL does it during boot.
pub fn set_platform(p: &'static &'static dyn HalPlatform) {
    PLATFORM.store(ptr::from_ref(p).cast_mut(), Ordering::Release);
}

/// The platform, once the HAL has registered it.
pub fn platform() -> Option<&'static dyn HalPlatform> {
    let p = PLATFORM.load(Ordering::Acquire);
    // SAFETY: PLATFORM only ever holds a pointer made from a &'static by
    // set_platform.
    (!p.is_null()).then(|| unsafe { *p })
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
