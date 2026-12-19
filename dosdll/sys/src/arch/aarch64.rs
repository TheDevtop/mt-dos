// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::asm;

use base_abi::DosStatus;

/// One kernel trap: x8 = nr, arguments in x0-x5, DosStatus back in x0.
///
/// # Safety
///
/// The arguments must be what call nr expects: any address in them is
/// one the kernel may write through.
#[inline(always)]
pub unsafe fn trap(nr: u32, a: [usize; 6]) -> DosStatus {
    let r: usize;
    // SAFETY: the kernel touches only the user memory the caller named.
    unsafe {
        asm!(
            "svc #0",
            inlateout("x0") a[0] => r,
            in("x1") a[1],
            in("x2") a[2],
            in("x3") a[3],
            in("x4") a[4],
            in("x5") a[5],
            in("x8") nr as usize,
            options(nostack),
        );
    }
    r as DosStatus
}
