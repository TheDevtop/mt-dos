// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The process runtime under dos.dll: startup info, a futex mutex, the
//! slab heap (29A), static TLS and threads (27A), init/fini arrays, and
//! DosExitProcess/DosAbort (28A).

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(test)]
extern crate std;

pub mod arrays;
pub mod heap;
pub mod tls;

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use base_abi::{DOS_INVALID_FID, DOS_TIMEOUT_INFINITE, DOS_WAIT_PRIVATE, DosStartupInfo, DosStatus};
use dosdll_sys as sys;

pub const PAGE: usize = 4096;

/// A lock whose waiters sleep in DosWaitAddress: 0 free, 1 held, 2 held
/// with sleepers.
pub struct Mutex<T> {
    state: AtomicU32,
    data: UnsafeCell<T>,
}

// SAFETY: data is only reached through a Guard, and one Guard at a time.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(v: T) -> Mutex<T> {
        Mutex { state: AtomicU32::new(0), data: UnsafeCell::new(v) }
    }

    pub fn lock(&self) -> Guard<'_, T> {
        if self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while self.state.swap(2, Ordering::Acquire) != 0 {
                let _ = sys::wait_address(self.state.as_ptr(), 2, DOS_WAIT_PRIVATE, DOS_TIMEOUT_INFINITE);
            }
        }
        Guard { m: self }
    }
}

pub struct Guard<'a, T> {
    m: &'a Mutex<T>,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock.
        unsafe { &*self.m.data.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard holds the lock.
        unsafe { &mut *self.m.data.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        if self.m.state.swap(0, Ordering::Release) == 2 {
            let _ = sys::wake_address(self.m.state.as_ptr(), DOS_WAIT_PRIVATE, 1);
        }
    }
}

static STARTUP: AtomicUsize = AtomicUsize::new(0);
static EXITING: AtomicBool = AtomicBool::new(false);
static FINI: Mutex<Option<fn()>> = Mutex::new(None);

/// Keeps the DosStartupInfo the kernel mapped for this process.
pub fn set_startup(info: *const DosStartupInfo) {
    STARTUP.store(info as usize, Ordering::Release);
}

/// DosGetStartupInfo: null until LdrInitializeThunk has stored it.
pub fn startup() -> *const DosStartupInfo {
    STARTUP.load(Ordering::Acquire) as *const DosStartupInfo
}

/// Sets what DosExitProcess runs before the exit trap: the loader's
/// walk over every module's DT_FINI_ARRAY.
pub fn set_fini(f: fn()) {
    *FINI.lock() = Some(f);
}

/// DosExitProcess: destructors once, then the raw exit trap. A second
/// caller, a destructor or another thread, exits straight away.
pub fn exit_process(code: i32) -> ! {
    if !EXITING.swap(true, Ordering::AcqRel) {
        let f = *FINI.lock();
        if let Some(f) = f {
            f();
        }
    }
    sys::exit_process(code)
}

/// DosAbort: "reason: error code" on stderr, if there is one, and the
/// raw exit trap: no destructors run.
pub fn abort(code: DosStatus, reason: &[u8]) -> ! {
    let info = startup();
    if !info.is_null() {
        // SAFETY: the kernel maps the startup info read-only for the
        // life of the process.
        let fid = unsafe { (*info).stderr_fid };
        if fid != DOS_INVALID_FID {
            let mut b = [0u8; 160];
            let n = message(&mut b, reason, code);
            let _ = sys::write(fid, 0, &b[..n]);
        }
    }
    // Never 0: an abort is not a success.
    sys::exit_process(code.max(1) as i32)
}

fn message(b: &mut [u8; 160], reason: &[u8], code: DosStatus) -> usize {
    let mut digits = [0u8; 10];
    let mut i = digits.len();
    let mut c = code;
    loop {
        i -= 1;
        digits[i] = b'0' + (c % 10) as u8;
        c /= 10;
        if c == 0 {
            break;
        }
    }
    let mut n = 0;
    let reason = &reason[..reason.len().min(b.len() - 32)];
    for part in [reason, b": error ", &digits[i..], b"\n"] {
        b[n..n + part.len()].copy_from_slice(part);
        n += part.len();
    }
    n
}
