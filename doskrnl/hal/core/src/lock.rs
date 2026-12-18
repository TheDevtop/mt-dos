// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! IRQL-raising spinlocks with global lock ranks (doskrnl-design.md §4.1).

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{Irql, cpu};

pub const MAX_CPUS: usize = 16;

// Ranks each CPU holds, one bit per rank. Only spinlocks are tracked, and
// they run at Dispatch or above, so the holder cannot be preempted and the
// set belongs to the CPU, not to a thread.
static HELD: [[AtomicU64; 4]; MAX_CPUS] = [const { [const { AtomicU64::new(0) }; 4] }; MAX_CPUS];

fn held() -> &'static [AtomicU64; 4] {
    &HELD[cpu().current_cpu_id().0 as usize]
}

fn top(h: &[AtomicU64; 4]) -> Option<u8> {
    (0..4).rev().find_map(|i| {
        let w = h[i].load(Ordering::Relaxed);
        (w != 0).then(|| (i * 64 + 63 - w.leading_zeros() as usize) as u8)
    })
}

/// A lock that raises the CPU to its Irql while held. Locks must be taken
/// in strictly ascending rank; debug builds panic otherwise. Sleeping
/// (Passive) locks are not spinlocks.
pub struct SpinLock<T> {
    locked: AtomicBool,
    rank: u8,
    irql: Irql,
    v: UnsafeCell<T>,
}

// SAFETY: the lock hands out at most one guard at a time, so T is only ever
// reached from one CPU at once.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(rank: u8, irql: Irql, v: T) -> SpinLock<T> {
        assert!(irql as u8 >= Irql::Dispatch as u8, "spinlocks run at Dispatch or above");
        SpinLock { locked: AtomicBool::new(false), rank, irql, v: UnsafeCell::new(v) }
    }

    pub fn lock(&self) -> SpinGuard<'_, T> {
        let c = cpu();
        let cur = c.current_irql();
        let old = if self.irql > cur {
            // SAFETY: the guard lowers back to cur when dropped.
            unsafe { c.raise_irql(self.irql) }
        } else {
            cur
        };
        if cfg!(debug_assertions) {
            let h = held();
            if let Some(t) = top(h) {
                assert!(self.rank > t, "lock rank {} taken while holding {}", self.rank, t);
            }
            h[self.rank as usize / 64].fetch_or(1 << (self.rank % 64), Ordering::Relaxed);
        }
        while self.locked.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            c.pause();
        }
        SpinGuard { lock: self, old }
    }
}

pub struct SpinGuard<'a, T> {
    lock: &'a SpinLock<T>,
    old: Irql,
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard is the only way to reach v while locked.
        unsafe { &*self.lock.v.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as deref; &mut self makes this the only reference.
        unsafe { &mut *self.lock.v.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        let l = self.lock;
        l.locked.store(false, Ordering::Release);
        if cfg!(debug_assertions) {
            held()[l.rank as usize / 64].fetch_and(!(1 << (l.rank % 64)), Ordering::Relaxed);
        }
        if self.old < l.irql {
            // SAFETY: lock raised from self.old on this CPU, which cannot
            // have changed while at Dispatch or above.
            unsafe { cpu().lower_irql(self.old) };
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::cell::Cell;
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::*;

    // Each test thread is its own CPU, so tests can run in parallel.
    struct Fake;

    static NEXT: AtomicU32 = AtomicU32::new(0);

    std::thread_local! {
        static ID: u32 = NEXT.fetch_add(1, Ordering::Relaxed) % MAX_CPUS as u32;
        static IRQL: Cell<Irql> = const { Cell::new(Irql::Passive) };
    }

    impl HalCpuCore for Fake {
        fn arch(&self) -> ArchKind {
            ArchKind::Amd64
        }
        fn current_cpu_id(&self) -> CpuId {
            CpuId(ID.with(|i| *i))
        }
        fn current_irql(&self) -> Irql {
            IRQL.with(|i| i.get())
        }
        unsafe fn raise_irql(&self, new_irql: Irql) -> Irql {
            IRQL.with(|i| i.replace(new_irql))
        }
        unsafe fn lower_irql(&self, old_irql: Irql) {
            IRQL.with(|i| i.set(old_irql))
        }
        fn halt(&self) {}
        fn pause(&self) {}
        fn flush_tlb_page(&self, _: VirtAddr) {}
        fn flush_tlb_all(&self) {}
        fn flush_icache_range(&self, _: VirtAddr, _: usize) {}
        fn clean_dcache_range(&self, _: VirtAddr, _: usize) {}
        fn inv_dcache_range(&self, _: VirtAddr, _: usize) {}
        fn get_random(&self, _: &mut [u8]) -> Result<usize, DosStatus> {
            unimplemented!()
        }
        unsafe fn port_read_u8(&self, _: u16) -> Result<u8, DosStatus> {
            unimplemented!()
        }
        unsafe fn port_write_u8(&self, _: u16, _: u8) -> Result<(), DosStatus> {
            unimplemented!()
        }
        fn pci_read_cfg(&self, _: u8, _: u8, _: u8, _: u8, _: u8) -> Result<u32, DosStatus> {
            unimplemented!()
        }
        unsafe fn pci_write_cfg(&self, _: u8, _: u8, _: u8, _: u8, _: u8, _: u32) -> Result<(), DosStatus> {
            unimplemented!()
        }
        fn monotonic_ns(&self) -> u64 {
            0
        }
        fn request_dispatch(&self) {}
        unsafe fn init_kernel_space(&self, _: PhysAddr, _: FrameAlloc) -> Result<(), DosStatus> {
            unimplemented!()
        }
        unsafe fn map_page(&self, _: PhysAddr, _: VirtAddr, _: PhysAddr, _: Prot, _: FrameAlloc) -> Result<(), DosStatus> {
            unimplemented!()
        }
        unsafe fn unmap_page(&self, _: PhysAddr, _: VirtAddr) -> Option<PhysAddr> {
            unimplemented!()
        }
        unsafe fn translate(&self, _: PhysAddr, _: VirtAddr) -> Option<PhysAddr> {
            unimplemented!()
        }
        unsafe fn switch_address_space(&self, _: PhysAddr) {}
        unsafe fn init_user_space(&self, _: PhysAddr, _: PhysAddr) {}
        unsafe fn free_user_space(&self, _: PhysAddr, _: &mut dyn FnMut(PhysAddr)) {}
        fn set_kernel_stack(&self, _: VirtAddr) {}
        unsafe fn enter_user(&self, _: usize, _: usize, _: usize, _: usize) -> ! {
            unimplemented!()
        }
        unsafe fn init_stack(&self, _: VirtAddr, _: ThreadEntry, _: usize) -> usize {
            unimplemented!()
        }
        unsafe fn switch_stack(&self, _: *mut usize, _: usize) {
            unimplemented!()
        }
        unsafe fn set_user_tp(&self, _: usize) {}
        fn copy_from_user(&self, _: &mut [u8], _: VirtAddr) -> Result<(), DosStatus> {
            unimplemented!()
        }
        fn copy_to_user(&self, _: VirtAddr, _: &[u8]) -> Result<(), DosStatus> {
            unimplemented!()
        }
    }

    static FAKE: &dyn HalCpuCore = &Fake;

    #[test]
    fn irql_and_ranks() {
        set_cpu(&FAKE);
        let a = SpinLock::new(50, Irql::Dispatch, 1);
        let b = SpinLock::new(90, Irql::Device, 2);
        {
            let ga = a.lock();
            assert_eq!(cpu().current_irql(), Irql::Dispatch);
            {
                let mut gb = b.lock();
                *gb += *ga;
                assert_eq!(cpu().current_irql(), Irql::Device);
            }
            assert_eq!(cpu().current_irql(), Irql::Dispatch);
        }
        assert_eq!(cpu().current_irql(), Irql::Passive);
        assert_eq!(*b.lock(), 3);
        assert_eq!(top(held()), None);
    }

    #[test]
    #[should_panic(expected = "lock rank 50 taken while holding 90")]
    fn rank_violation() {
        set_cpu(&FAKE);
        let a = SpinLock::new(50, Irql::Dispatch, ());
        let b = SpinLock::new(90, Irql::Device, ());
        let _gb = b.lock();
        let _ga = a.lock();
    }
}
