// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sleeping lock for the Passive-level ranks (10-40, mtoskrnl-design.md
//! §4.1): a futex on its own state word. Held ranks are tracked per thread,
//! since the holder may sleep and another thread run on the CPU.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};

use base_abi::{MTOS_TIMEOUT_INFINITE, MTOS_WAIT_PRIVATE};
use mtoskrnl_hal_core::{Irql, cpu};

use crate::{SCHED, futex_wait, futex_wake, started};

const UNLOCKED: u32 = 0;
const LOCKED: u32 = 1;
const CONTENDED: u32 = 2;

pub struct Mutex<T> {
    state: AtomicU32,
    rank: u8,
    v: UnsafeCell<T>,
}

// SAFETY: the lock hands out at most one guard at a time, so T is only ever
// reached by one thread at once.
unsafe impl<T: Send> Sync for Mutex<T> {}

fn track(rank: u8, take: bool) {
    // Before the scheduler starts there is a single context and no thread
    // to charge the rank to.
    if !cfg!(debug_assertions) || !started() {
        return;
    }
    let mut s = SCHED.lock();
    let tid = s.current();
    let h = &mut s.thread(tid).held;
    let (w, b) = (rank as usize / 64, 1u64 << (rank % 64));
    if !take {
        h[w] &= !b;
        return;
    }
    if let Some(top) = (0..4).rev().find(|&i| h[i] != 0).map(|i| i * 64 + 63 - h[i].leading_zeros() as usize) {
        assert!(rank as usize > top, "mutex rank {rank} taken while holding {top}");
    }
    h[w] |= b;
}

impl<T> Mutex<T> {
    pub const fn new(rank: u8, v: T) -> Mutex<T> {
        Mutex { state: AtomicU32::new(UNLOCKED), rank, v: UnsafeCell::new(v) }
    }

    pub fn lock(&self) -> MutexGuard<'_, T> {
        if started() {
            assert!(cpu().current_irql() < Irql::Dispatch, "ts: mutex at dispatch level");
        }
        track(self.rank, true);
        if self.state.compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            return MutexGuard { lock: self };
        }
        while self.state.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {
            if !started() {
                core::hint::spin_loop();
                continue;
            }
            let same = || self.state.load(Ordering::Relaxed) == CONTENDED;
            let _ = futex_wait(0, self.state.as_ptr() as usize, MTOS_WAIT_PRIVATE, &same, MTOS_TIMEOUT_INFINITE);
        }
        MutexGuard { lock: self }
    }
}

pub struct MutexGuard<'a, T> {
    lock: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard is the only way to reach v while locked.
        unsafe { &*self.lock.v.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as deref; &mut self makes this the only reference.
        unsafe { &mut *self.lock.v.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        let l = self.lock;
        if l.state.swap(UNLOCKED, Ordering::Release) == CONTENDED && started() {
            let _ = futex_wake(0, l.state.as_ptr() as usize, MTOS_WAIT_PRIVATE, 1);
        }
        track(l.rank, false);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::sync::Arc;
    use std::thread;

    use super::*;

    // Before the scheduler starts, contention spins: enough for host threads.
    #[test]
    fn exclusive() {
        let m = Arc::new(Mutex::new(10, 0u64));
        let hs: std::vec::Vec<_> = (0..4)
            .map(|_| {
                let m = m.clone();
                thread::spawn(move || {
                    for _ in 0..10_000 {
                        *m.lock() += 1;
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(*m.lock(), 40_000);
    }
}
