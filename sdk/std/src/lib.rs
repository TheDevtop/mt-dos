// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! MtOS programs over mtos.dll (8A), in safe Rust. exe! makes the crate
//! an exe: the MT_KIND_EXE note, _start calling main, the heap as global
//! allocator and a panic handler. It expands to unsafe attributes on
//! sdk-std's word, so the program itself can #![forbid(unsafe_code)].

#![no_std]
// exe!'s unsafe attributes must expand in forbid(unsafe_code) crates.
#![allow(internal_features)]
#![feature(allow_internal_unsafe)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod ffi;
mod fid;
mod process;

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::fmt::{self, Write};

use base_abi::{MTOS_API_VERSION, MTOS_ERR_IO, MtStartupInfo, MtStatus, MtStr, MT_KIND_EXE};

pub use base_abi;
pub use fid::{Fid, OAPPEND, ORDWR, OREAD, OTRUNC, OWRITE, QID_DIR, QID_FILE, bind, cwd, mount, open, pipe, post_srv, read, set_cwd, walk, write_all};
pub use process::{Process, load_driver, unload_driver};

fn info() -> &'static MtStartupInfo {
    // SAFETY: mtos.dll stores the startup info before any exe code runs,
    // and the kernel maps it read-only for the life of the process.
    unsafe { &*ffi::MtGetStartupInfo() }
}

/// The arguments, argv[0] first. One that is not UTF-8 comes as "".
pub fn args() -> impl Iterator<Item = &'static str> {
    let i = info();
    (0..i.argc as usize).map(move |k| {
        // SAFETY: argv holds argc MtStrs, mapped with the startup info.
        let a = unsafe { &*(i.argv as *const MtStr).add(k) };
        // SAFETY: as above, for the bytes each one points at.
        let b = unsafe { core::slice::from_raw_parts(a.ptr as *const u8, a.len) };
        core::str::from_utf8(b).unwrap_or("")
    })
}

/// The standard fids, MTOS_INVALID_FID for none. They are the process's
/// for its whole life: never clunk them.
pub fn stdin() -> u32 {
    info().stdin_fid
}

pub fn stdout() -> u32 {
    info().stdout_fid
}

pub fn stderr() -> u32 {
    info().stderr_fid
}

/// The capabilities this process was started with (MTOS_CAP_*).
pub fn caps() -> u32 {
    info().cap_mask
}

/// Runs the destructors and ends the process.
pub fn exit(code: i32) -> ! {
    ffi::MtExitProcess(code)
}

/// (monotonic ns, unix ns); unix is 0 until there is a wall clock.
pub fn time() -> Result<(u64, u64), MtStatus> {
    let (mut mono, mut unix) = (0, 0);
    // SAFETY: mono and unix are live for the call.
    ffi::ok(unsafe { ffi::MtQueryTime(&mut mono, &mut unix) })?;
    Ok((mono, unix))
}

/// Waits ns nanoseconds: a wait on a word nobody wakes.
pub fn sleep(ns: u64) {
    let word = 0u32;
    // SAFETY: word is live for the call; any status ends the sleep.
    let _ = unsafe { ffi::MtWaitAddress(&word, 0, base_abi::MTOS_WAIT_PRIVATE, ns) };
}

pub fn random(out: &mut [u8]) -> Result<(), MtStatus> {
    // SAFETY: out is live for the call.
    ffi::ok(unsafe { ffi::MtGetRandom(ffi::buf_mut(out)) })
}

/// Writes to a raw fid, such as stdout(); what print! uses.
pub struct Out(pub u32);

impl Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        fid::write_all(self.0, 0, s.as_bytes()).map_err(|_| fmt::Error)
    }
}

#[doc(hidden)]
pub fn print_to(fid: u32, args: fmt::Arguments) {
    let _ = Out(fid).write_fmt(args);
}

#[macro_export]
macro_rules! print {
    ($($a:tt)*) => { $crate::print_to($crate::stdout(), format_args!($($a)*)) };
}

#[macro_export]
macro_rules! println {
    ($($a:tt)*) => { $crate::print_to($crate::stdout(), format_args!("{}\n", format_args!($($a)*))) };
}

#[macro_export]
macro_rules! eprint {
    ($($a:tt)*) => { $crate::print_to($crate::stderr(), format_args!($($a)*)) };
}

#[macro_export]
macro_rules! eprintln {
    ($($a:tt)*) => { $crate::print_to($crate::stderr(), format_args!("{}\n", format_args!($($a)*))) };
}

/// The global allocator exe! installs: mtos.dll's heap.
pub struct Heap;

// SAFETY: MtHeap* honour size and align, and are given back the size and
// align each block was allocated with.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ffi::MtHeapAlloc(l.size(), l.align()) as *mut u8
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: p came from alloc or realloc with l.
        unsafe { ffi::MtHeapFree(p as *mut c_void, l.size(), l.align()) }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as for dealloc.
        unsafe { ffi::MtHeapRealloc(p as *mut c_void, l.size(), new_size, l.align()) as *mut u8 }
    }
}

/// An MtOS PT_NOTE (mtos-design.md §7.2).
#[doc(hidden)]
#[repr(C, align(4))]
pub struct MtNote {
    namesz: u32,
    descsz: u32,
    kind: u32,
    name: [u8; 8],
    desc: [u32; 2],
}

#[doc(hidden)]
pub const EXE_NOTE: MtNote = MtNote { namesz: 5, descsz: 8, kind: MT_KIND_EXE, name: *b"MTOS\0\0\0\0", desc: [MTOS_API_VERSION, 0] };

// A panic message, cut to fit.
struct Line {
    buf: [u8; 256],
    n: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            if self.n + c.len_utf8() > self.buf.len() {
                break;
            }
            self.n += c.encode_utf8(&mut self.buf[self.n..]).len();
        }
        Ok(())
    }
}

/// The panic handler exe! installs: the message goes to stderr and the
/// process aborts, its destructors not run.
#[doc(hidden)]
pub fn panic(p: &core::panic::PanicInfo) -> ! {
    let mut l = Line { buf: [0; 256], n: 0 };
    let _ = write!(l, "panic: {}", p.message());
    let reason = MtStr { ptr: l.buf.as_ptr() as usize, len: l.n };
    // SAFETY: reason is live for the call, which does not return.
    unsafe { ffi::MtAbort(MTOS_ERR_IO, reason) }
}

/// Makes the crate an exe whose entry is main: fn() -> i32, the return
/// value its exit code.
#[macro_export]
#[allow_internal_unsafe]
macro_rules! exe {
    ($main:path) => {
        #[unsafe(link_section = ".mtnote")]
        #[used]
        static MT_NOTE: $crate::MtNote = $crate::EXE_NOTE;

        #[global_allocator]
        static MT_HEAP: $crate::Heap = $crate::Heap;

        /// The exe's entry (MtEntryFn), called by mtos.dll.
        #[unsafe(no_mangle)]
        extern "C" fn _start(_: *const core::ffi::c_void) -> i32 {
            $main()
        }

        #[panic_handler]
        fn mt_panic(p: &core::panic::PanicInfo) -> ! {
            $crate::panic(p)
        }
    };
}
