// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The user-mode loader. LdrInitializeThunk (mtdll-dll) runs start and
//! then main on thread 0 of every process; LdrLoad, LdrUnload and
//! LdrGetSymbol serve DLLs at run time. DLLs come from \lib\ only (27A).

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(test)]
extern crate std;

mod elf;
mod registry;
mod reloc;

use base_abi::{MTOS_API_VERSION, MTOS_ERR_ABI_MISMATCH, MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUSY, MTOS_ERR_INVALID_ARG, MtStartupInfo, MtStatus};
use mtdll_rt::{self as rt, arrays};
use mtdll_sys as sys;

use elf::Image;
use registry::{DLL, EXE, MODULES, REGISTRY};

type Entry = unsafe extern "C" fn(*const MtStartupInfo) -> i32;

/// LdrInitializeThunk's first stage, before the thread has TLS:
/// relocates mtos.dll, then loads, relocates and protects the exe's
/// DT_NEEDED. Returns the TLS bytes main must be given.
///
/// # Safety
///
/// Called once, on thread 0, with the kernel's startup info, the exe's
/// bias and mtos.dll's own, before anything else of mtos.dll runs.
pub unsafe extern "C" fn start(info: *const MtStartupInfo, exe: usize, dll: usize) -> usize {
    // SAFETY: per the caller.
    if !unsafe { reloc::relocate_self(dll) } {
        sys::exit_process(MTOS_ERR_BAD_FORMAT as i32);
    }
    rt::set_startup(info);
    // SAFETY: the kernel maps the startup info read-only for the life of
    // the process.
    if unsafe { (*info).abi_version } != MTOS_API_VERSION {
        rt::abort(MTOS_ERR_ABI_MISMATCH, b"mtos.dll: startup info");
    }
    // SAFETY: the kernel mapped both images, headers first.
    if let Err(e) = unsafe { link(exe, dll) } {
        rt::abort(e, b"mtos.dll: loading the exe");
    }
    rt::set_fini(fini_all);
    rt::tls::size()
}

/// # Safety
///
/// As for start.
unsafe fn link(exe: usize, dll: usize) -> Result<(), MtStatus> {
    let mut r = REGISTRY.lock();
    // The exe heads the table (EXE) and so static TLS: its local-exec
    // code expects its block first.
    // SAFETY: per the caller.
    let exe = unsafe { Image::read(exe) }?;
    // SAFETY: per the caller.
    let dll = unsafe { Image::read(dll) }?;
    r.seed(exe)?;
    r.seed(dll)?;
    r.load_deps(DLL)?;
    r.load_deps(EXE)?;
    r.link()
}

/// LdrInitializeThunk's second stage: TLS in area, the constructors,
/// dependencies first, then the exe's entry, whose return value is the
/// exit code.
///
/// # Safety
///
/// Called once, on thread 0 after start, with area the top of its
/// stack, holding at least the bytes start returned.
pub unsafe extern "C" fn main(area: usize) -> ! {
    // SAFETY: per the caller.
    unsafe { rt::tls::init(area) };
    let mut inits = [(0, 0); MODULES];
    let mut n = 0;
    let entry = {
        let mut r = REGISTRY.lock();
        r.ready(DLL, &mut inits, &mut n);
        r.ready(EXE, &mut inits, &mut n);
        r.module(EXE).map(|m| m.img.entry)
    };
    for &(arr, k) in &inits[..n] {
        // SAFETY: the module is relocated and Ready.
        unsafe { arrays::run(arr, k, false) };
    }
    let Some(entry) = entry else {
        rt::abort(MTOS_ERR_BAD_FORMAT, b"mtos.dll: no exe");
    };
    // SAFETY: the kernel checked that the entry is in the exe's code.
    let entry: Entry = unsafe { core::mem::transmute(entry) };
    // SAFETY: an exe's entry is a MtEntryFn.
    let code = unsafe { entry(rt::startup()) };
    rt::exit_process(code)
}

/// What MtExitProcess runs: every DT_FINI_ARRAY, the latest-initialized
/// module first.
fn fini_all() {
    let mut last = u32::MAX;
    loop {
        let Some((seq, (arr, n))) = REGISTRY.lock().before(last) else {
            return;
        };
        last = seq;
        // SAFETY: the module is Ready and stays mapped: nothing unloads
        // while the process exits.
        unsafe { arrays::run(arr, n, true) };
    }
}

/// Finalizes and unmaps the released modules.
fn reap() {
    loop {
        let Some(m) = REGISTRY.lock().take_dying() else {
            return;
        };
        if m.seq != 0 {
            // SAFETY: the module was Ready and is still mapped.
            unsafe { arrays::run(m.img.fini.0, m.img.fini.1, true) };
        }
        // SAFETY: out of the table, finalized: nothing uses it.
        let _ = unsafe { sys::unmap_view(m.span.0, m.span.1) };
    }
}

/// LdrLoad: name is a bare DLL name under \lib\.
pub fn load(name: &[u8]) -> Result<u64, MtStatus> {
    let bad = name.is_empty() || name.iter().any(|&c| c == b'\\' || c == b'/' || c == 0) || name.windows(2).any(|w| w == b"..");
    if bad {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let mut inits = [(0, 0); MODULES];
    let mut n = 0;
    let r = {
        let mut reg = REGISTRY.lock();
        let r = reg.load(name, false).and_then(|i| match reg.link() {
            Ok(()) => Ok(i),
            Err(e) => {
                reg.release(i);
                Err(e)
            }
        });
        if let Ok(i) = r {
            reg.ready(i, &mut inits, &mut n);
        }
        r
    };
    reap();
    for &(arr, k) in &inits[..n] {
        // SAFETY: the module is relocated and Ready.
        unsafe { arrays::run(arr, k, false) };
    }
    r.map(|i| i as u64 + 1)
}

/// LdrUnload: the exe, mtos.dll and the exe's DT_NEEDED stay (26B).
pub fn unload(h: u64) -> Result<(), MtStatus> {
    {
        let mut reg = REGISTRY.lock();
        let i = reg.handle(h)?;
        if reg.pinned(i) {
            return Err(MTOS_ERR_BUSY);
        }
        reg.release(i);
    }
    reap();
    Ok(())
}

/// LdrGetSymbol.
pub fn symbol(h: u64, name: &[u8]) -> Result<usize, MtStatus> {
    let reg = REGISTRY.lock();
    let i = reg.handle(h)?;
    reg.symbol(i, name)
}
