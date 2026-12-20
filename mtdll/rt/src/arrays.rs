// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! DT_INIT_ARRAY and DT_FINI_ARRAY.

/// Calls the n function pointers at arr, last first if reverse. 0 and !0
/// entries are skipped, as the ELF gABI allows.
///
/// # Safety
///
/// arr..arr+8n must hold the relocated pointers of a loaded module's
/// init or fini array.
pub unsafe fn run(arr: usize, n: usize, reverse: bool) {
    for i in 0..n {
        let i = if reverse { n - 1 - i } else { i };
        // SAFETY: inside the array, per the caller.
        let f = unsafe { ((arr + i * 8) as *const usize).read_unaligned() };
        if f == 0 || f == usize::MAX {
            continue;
        }
        // SAFETY: a constructor or destructor of a loaded module.
        let f: extern "C" fn() = unsafe { core::mem::transmute(f) };
        f();
    }
}
