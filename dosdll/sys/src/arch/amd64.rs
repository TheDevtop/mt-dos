// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::arch::asm;

use base_abi::DosStatus;

/// One kernel trap: rax = nr, arguments in rdi, rsi, rdx, r10, r8, r9,
/// DosStatus back in rax; syscall itself clobbers rcx and r11.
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
            "syscall",
            inlateout("rax") nr as usize => r,
            in("rdi") a[0],
            in("rsi") a[1],
            in("rdx") a[2],
            in("r10") a[3],
            in("r8") a[4],
            in("r9") a[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    r as DosStatus
}
