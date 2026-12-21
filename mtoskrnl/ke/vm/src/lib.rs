// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory core: PFN database, kernel page tables, the non-paged kernel
//! heap (the global allocator), kernel stacks, DMA and MMIO.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

mod frames;
mod heap;

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use base_abi::{MTOS_ERR_EXISTS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MtStatus};
use base_bootabi::{BootMemoryKind, BootMemoryRegion, HHDM_BASE, MMIO_BASE};
use mtoskrnl_hal_core::{
    Irql, KSTACK_BASE, KSTACK_SIZE, KSTACK_SLOT, KSTACK_SLOTS, PhysAddr, Prot, SYS_BASE, SYS_SIZE, SpinLock, VirtAddr, cpu, platform,
};

use frames::{Frames, PAGE};
use heap::Pool;

const RW: Prot = Prot { write: true, exec: false, user: false, device: false };
const DEVICE: Prot = Prot { write: true, exec: false, user: false, device: true };

struct Vm {
    frames: Frames<'static>,
    root: PhysAddr,
}

// Ranks per mtoskrnl-design.md §4.1: the heap may take frames, never the
// reverse.
static VM: SpinLock<Option<Vm>> = SpinLock::new(70, Irql::Dispatch, None);
static HEAP: SpinLock<Kheap> = SpinLock::new(60, Irql::Dispatch, Kheap { pool: Pool::new(), stack_next: 0, stack_free: 0 });

struct Kheap {
    pool: Pool,
    stack_next: usize,
    // Freed stacks stay mapped, linked through their lowest word.
    stack_free: usize,
}

fn hhdm(pa: u64) -> usize {
    (HHDM_BASE + pa) as usize
}

fn zeroed(f: &mut Frames) -> Option<PhysAddr> {
    let pa = f.alloc()?;
    // SAFETY: pa is a frame we now own, mapped in the HHDM.
    unsafe { ptr::write_bytes(hhdm(pa) as *mut u8, 0, PAGE as usize) };
    Some(PhysAddr(pa))
}

/// Builds the PFN database from the boot memory map, drops the identity
/// trampoline, prepares the kernel half for sharing and reclaims the boot
/// loader's memory. The heap works from here on.
///
/// # Safety
/// Once, on the boot CPU. map must be the bootloader's memory map and root
/// the running kernel root; nothing may run from lower-half addresses.
pub unsafe fn init(map: &[BootMemoryRegion], root: PhysAddr) -> Result<(), MtStatus> {
    let ram = || map.iter().filter(|r| r.kind != BootMemoryKind::Reserved as u32);
    keep_ram(ram().map(|r| (r.phys_start, r.phys_start + r.page_count * PAGE)));
    let lo = ram().map(|r| r.phys_start / PAGE).min().ok_or(MTOS_ERR_NO_MEM)?;
    let hi = ram().map(|r| r.phys_start / PAGE + r.page_count).max().ok_or(MTOS_ERR_NO_MEM)?;
    let n = (hi - lo) as usize;
    let pages = (n * 4).div_ceil(PAGE as usize) as u64;
    let home = map
        .iter()
        .find(|r| r.kind == BootMemoryKind::Usable as u32 && r.page_count >= pages)
        .ok_or(MTOS_ERR_NO_MEM)?;
    // SAFETY: home is usable RAM nobody else owns, mapped in the HHDM and
    // large enough for n counts.
    let refs = unsafe { core::slice::from_raw_parts_mut(hhdm(home.phys_start) as *mut u32, n) };
    let mut f = Frames::new(lo, refs);
    for r in map.iter().filter(|r| r.kind == BootMemoryKind::Usable as u32) {
        f.release(r.phys_start, r.page_count);
    }
    f.reserve(home.phys_start, pages);

    let c = cpu();
    // SAFETY: root is the running root and nothing runs below (caller).
    unsafe { c.init_kernel_space(root, &mut || zeroed(&mut f))? };
    c.flush_tlb_all();
    *VM.lock() = Some(Vm { frames: f, root });
    // SAFETY: the trampoline is gone, so nothing uses the loader's memory.
    unsafe { reclaim(map, BootMemoryKind::BootReclaimable) };
    Ok(())
}

// RAM as the boot memory map gave it (every region not Reserved), merged:
// the map itself is boot memory, gone after init. Past RAM_RANGES the last
// range swallows the rest, which only refuses more.
const RAM_RANGES: usize = 32;
static RAM: SpinLock<([(u64, u64); RAM_RANGES], usize)> = SpinLock::new(72, Irql::Dispatch, ([(0, 0); RAM_RANGES], 0));

fn keep_ram(regions: impl Iterator<Item = (u64, u64)>) {
    let mut g = RAM.lock();
    let (r, n) = &mut *g;
    for (a, b) in regions {
        if let Some(e) = r[..*n].iter_mut().find(|e| a <= e.1 && b >= e.0) {
            *e = (e.0.min(a), e.1.max(b));
        } else if *n < RAM_RANGES {
            r[*n] = (a, b);
            *n += 1;
        } else {
            r[RAM_RANGES - 1] = (r[RAM_RANGES - 1].0.min(a), r[RAM_RANGES - 1].1.max(b));
        }
    }
}

/// Whether [pa, pa+len) touches RAM: what MtMapDevice refuses.
pub fn is_ram(pa: u64, len: u64) -> bool {
    let end = pa.saturating_add(len);
    let g = RAM.lock();
    g.0[..g.1].iter().any(|&(a, b)| pa < b && end > a)
}

/// Frees every region of kind in the boot memory map: BootBundle once
/// Phase 1 is done with boot.bnd.
///
/// # Safety
/// After init. Nothing may use the memory of those regions again.
pub unsafe fn reclaim(map: &[BootMemoryRegion], kind: BootMemoryKind) {
    let mut vm = VM.lock();
    let f = &mut vm.as_mut().expect("vm: reclaim before init").frames;
    for r in map.iter().filter(|r| r.kind == kind as u32) {
        f.release(r.phys_start, r.page_count);
    }
}

pub fn free_pages() -> usize {
    VM.lock().as_ref().map_or(0, |vm| vm.frames.nfree())
}

pub fn kernel_root() -> PhysAddr {
    VM.lock().as_ref().expect("vm: kernel_root before init").root
}

/// One zeroed frame, owned by the caller until free_frame.
pub fn alloc_frame() -> Result<PhysAddr, MtStatus> {
    zeroed(&mut VM.lock().as_mut().ok_or(MTOS_ERR_NO_MEM)?.frames).ok_or(MTOS_ERR_NO_MEM)
}

pub fn free_frame(pa: PhysAddr) {
    VM.lock().as_mut().expect("vm: free_frame before init").frames.put(pa.0);
}

/// Where the frame at pa can be reached in the kernel (the HHDM).
pub fn frame_ptr(pa: PhysAddr) -> *mut u8 {
    hhdm(pa.0) as *mut u8
}

/// A new user address space sharing the kernel half.
pub fn new_space() -> Result<PhysAddr, MtStatus> {
    let root = alloc_frame()?;
    let k = kernel_root();
    // SAFETY: root is a fresh zeroed frame; k is the prepared kernel root.
    unsafe { cpu().init_user_space(root, k) };
    Ok(root)
}

/// Frees a user space's page tables. Its mapped frames belong to whoever
/// mapped them.
///
/// # Safety
/// root came from new_space and no CPU runs on it.
pub unsafe fn free_space(root: PhysAddr) {
    let mut g = VM.lock();
    let vm = g.as_mut().expect("vm: free_space before init");
    // SAFETY: forwarded from the caller.
    unsafe { cpu().free_user_space(root, &mut |pa| _ = vm.frames.put(pa.0)) };
    vm.frames.put(root.0);
}

/// Maps a user page; prot.user must be set.
///
/// # Safety
/// root came from new_space; pa is a frame the caller keeps alive while
/// mapped.
pub unsafe fn map_user(root: PhysAddr, va: VirtAddr, pa: PhysAddr, prot: Prot) -> Result<(), MtStatus> {
    if !prot.user || !mtoskrnl_hal_core::user_range_ok(va, PAGE as usize) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let mut g = VM.lock();
    let f = &mut g.as_mut().ok_or(MTOS_ERR_NO_MEM)?.frames;
    // SAFETY: va is a user address of a user space (caller).
    unsafe { cpu().map_page(root, va, pa, prot, &mut || zeroed(f)) }
}

/// Unmaps a user page, flushes it from the TLB and returns its frame.
///
/// # Safety
/// root came from new_space; nothing in the kernel holds on to the page.
pub unsafe fn unmap_user(root: PhysAddr, va: VirtAddr) -> Option<PhysAddr> {
    let _g = VM.lock();
    let c = cpu();
    // SAFETY: forwarded from the caller.
    let pa = unsafe { c.unmap_page(root, va) };
    c.flush_tlb_page(va);
    pa
}

/// Physically contiguous memory for devices, returned with its HHDM
/// address; it ends below max_phys and below what the platform's DMA
/// reaches.
pub fn alloc_dma(len: usize, align: usize, max_phys: u64) -> Result<(PhysAddr, VirtAddr), MtStatus> {
    if len == 0 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let max_phys = platform().map_or(max_phys, |p| max_phys.min(p.dma_constraints().max_phys));
    let n = len.div_ceil(PAGE as usize);
    let a = (align / PAGE as usize).max(1);
    let mut g = VM.lock();
    let vm = g.as_mut().ok_or(MTOS_ERR_NO_MEM)?;
    let pa = vm.frames.alloc_run(n, a, max_phys).ok_or(MTOS_ERR_NO_MEM)?;
    Ok((PhysAddr(pa), VirtAddr(hhdm(pa))))
}

pub fn free_dma(pa: PhysAddr, len: usize) {
    let mut g = VM.lock();
    let vm = g.as_mut().expect("vm: free_dma before init");
    for k in 0..len.div_ceil(PAGE as usize) as u64 {
        vm.frames.put(pa.0 + k * PAGE);
    }
}

pub fn dma_sync(va: VirtAddr, len: usize, to_device: bool) {
    if to_device {
        cpu().clean_dcache_range(va, len);
    } else {
        cpu().inv_dcache_range(va, len);
    }
}

/// Maps device memory uncached at MMIO_BASE + phys. Pages the bootloader
/// already mapped there are left as they are.
///
/// # Safety
/// [pa, pa+len) must be device memory the caller owns.
pub unsafe fn map_mmio(pa: PhysAddr, len: usize) -> Result<VirtAddr, MtStatus> {
    let start = pa.0 & !(PAGE - 1);
    let end = pa.0.checked_add(len as u64).ok_or(MTOS_ERR_INVALID_ARG)?.next_multiple_of(PAGE);
    if len == 0 || end > SYS_BASE as u64 - MMIO_BASE {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let c = cpu();
    let mut g = VM.lock();
    let vm = g.as_mut().ok_or(MTOS_ERR_NO_MEM)?;
    for p in (start..end).step_by(PAGE as usize) {
        let va = VirtAddr((MMIO_BASE + p) as usize);
        // SAFETY: vm.root is the kernel root, its tables in the HHDM.
        match unsafe { c.translate(vm.root, va) } {
            Some(x) if x.0 == p => continue,
            Some(_) => return Err(MTOS_ERR_EXISTS),
            None => {}
        }
        let f = &mut vm.frames;
        // SAFETY: va is in the MMIO window, unmapped, and the caller owns
        // the device page.
        unsafe { c.map_page(vm.root, va, PhysAddr(p), DEVICE, &mut || zeroed(f))? };
    }
    Ok(VirtAddr((MMIO_BASE + pa.0) as usize))
}

/// # Safety
/// [va, va+len) must come from map_mmio and be unused.
pub unsafe fn unmap_mmio(va: VirtAddr, len: usize) {
    let c = cpu();
    let g = VM.lock();
    let vm = g.as_ref().expect("vm: unmap_mmio before init");
    let start = va.0 & !(PAGE as usize - 1);
    for v in (start..va.0 + len).step_by(PAGE as usize) {
        // SAFETY: the caller is done with this MMIO page.
        if unsafe { c.unmap_page(vm.root, VirtAddr(v)) }.is_some() {
            c.flush_tlb_page(VirtAddr(v));
        }
    }
}

/// Maps the frame pa at va in the sys-*.sys window.
///
/// # Safety
/// va must be an unused page of the window that the caller owns, and pa a
/// frame it owns.
pub unsafe fn map_sys(va: VirtAddr, pa: PhysAddr, prot: Prot) -> Result<(), MtStatus> {
    if va.0 < SYS_BASE || va.0 - SYS_BASE >= SYS_SIZE || va.0 % PAGE as usize != 0 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let c = cpu();
    let mut g = VM.lock();
    let vm = g.as_mut().ok_or(MTOS_ERR_NO_MEM)?;
    let f = &mut vm.frames;
    // SAFETY: the caller owns va and pa (contract above).
    unsafe { c.map_page(vm.root, va, pa, prot, &mut || zeroed(f)) }
}

/// Unmaps va in the sys-*.sys window and returns the frame it mapped.
///
/// # Safety
/// Nothing may use the page any more.
pub unsafe fn unmap_sys(va: VirtAddr) -> Option<PhysAddr> {
    if va.0 < SYS_BASE || va.0 - SYS_BASE >= SYS_SIZE {
        return None;
    }
    let c = cpu();
    let g = VM.lock();
    let vm = g.as_ref()?;
    // SAFETY: the caller is done with the page.
    let pa = unsafe { c.unmap_page(vm.root, va) }?;
    c.flush_tlb_page(va);
    Some(pa)
}

/// A KSTACK_SIZE kernel stack with an unmapped guard below it.
pub struct KStack(usize);

impl KStack {
    pub fn top(&self) -> VirtAddr {
        VirtAddr(self.0 + KSTACK_SLOT)
    }

    fn bottom(&self) -> *mut usize {
        (self.0 + KSTACK_SLOT - KSTACK_SIZE) as *mut usize
    }
}

impl Drop for KStack {
    fn drop(&mut self) {
        let mut h = HEAP.lock();
        // SAFETY: the stack is mapped and nobody runs on it any more.
        unsafe { self.bottom().write(h.stack_free) };
        h.stack_free = self.0;
    }
}

pub fn alloc_stack() -> Result<KStack, MtStatus> {
    let mut h = HEAP.lock();
    if h.stack_free != 0 {
        let s = KStack(h.stack_free);
        // SAFETY: freed stacks stay mapped and hold the next link.
        h.stack_free = unsafe { s.bottom().read() };
        return Ok(s);
    }
    if h.stack_next == KSTACK_SLOTS {
        return Err(MTOS_ERR_NO_MEM);
    }
    let s = KStack(KSTACK_BASE + h.stack_next * KSTACK_SLOT);
    let c = cpu();
    let mut g = VM.lock();
    let vm = g.as_mut().ok_or(MTOS_ERR_NO_MEM)?;
    let bottom = s.bottom() as usize;
    for va in (bottom..s.top().0).step_by(PAGE as usize) {
        let Some(pa) = vm.frames.alloc() else {
            unmap_stack(vm, bottom, va);
            return Err(MTOS_ERR_NO_MEM);
        };
        let f = &mut vm.frames;
        // SAFETY: va lies in a never-used slot of the stack window.
        if let Err(e) = unsafe { c.map_page(vm.root, VirtAddr(va), PhysAddr(pa), RW, &mut || zeroed(f)) } {
            vm.frames.put(pa);
            unmap_stack(vm, bottom, va);
            return Err(e);
        }
    }
    h.stack_next += 1;
    Ok(s)
}

fn unmap_stack(vm: &mut Vm, from: usize, to: usize) {
    let c = cpu();
    for va in (from..to).step_by(PAGE as usize) {
        // SAFETY: va was just mapped by alloc_stack and never used.
        if let Some(pa) = unsafe { c.unmap_page(vm.root, VirtAddr(va)) } {
            c.flush_tlb_page(VirtAddr(va));
            vm.frames.put(pa.0);
        }
    }
}

pub fn in_stack_guard(va: VirtAddr) -> bool {
    let Some(off) = va.0.checked_sub(KSTACK_BASE) else {
        return false;
    };
    off < KSTACK_SLOTS * KSTACK_SLOT && off % KSTACK_SLOT < KSTACK_SLOT - KSTACK_SIZE
}

/// Every kernel page fault is a bug in M1: nothing kernel-side is paged.
pub fn page_fault(va: VirtAddr) -> ! {
    if in_stack_guard(va) {
        panic!("kernel stack overflow at {:#x}", va.0);
    }
    panic!("kernel page fault at {:#x}", va.0);
}

/// The kernel heap, registered as #[global_allocator] by mtoskrnl-ex. Small
/// blocks come from size-class pools, the rest from whole frames; both are
/// used through the HHDM. It never blocks and returns null when out of
/// memory or before init.
pub struct Heap;

fn large(l: Layout) -> (usize, usize) {
    (l.size().div_ceil(PAGE as usize), (l.align() / PAGE as usize).max(1))
}

// SAFETY: blocks are handed out once until freed, sized and aligned for
// their layout: pool classes round up to a power of two >= align, and
// page runs are page-aligned (or more) through the HHDM.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if let Some(c) = heap::class(l.size(), l.align()) {
            let mut h = HEAP.lock();
            let mut page = || VM.lock().as_mut()?.frames.alloc().map(hhdm);
            // SAFETY: page hands out fresh HHDM frames owned by the pool.
            return unsafe { h.pool.alloc(c, &mut page) }.map_or(ptr::null_mut(), |b| b as *mut u8);
        }
        let (n, a) = large(l);
        let mut g = VM.lock();
        let Some(vm) = g.as_mut() else {
            return ptr::null_mut();
        };
        vm.frames.alloc_run(n, a, u64::MAX).map_or(ptr::null_mut(), |pa| hhdm(pa) as *mut u8)
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if let Some(c) = heap::class(l.size(), l.align()) {
            // SAFETY: p came from alloc with the same layout, so class c.
            unsafe { HEAP.lock().pool.free(c, p as usize) };
            return;
        }
        let (n, _) = large(l);
        let mut g = VM.lock();
        let vm = g.as_mut().expect("vm: dealloc before init");
        let pa = p as u64 - HHDM_BASE;
        for k in 0..n as u64 {
            vm.frames.put(pa + k * PAGE);
        }
    }
}
