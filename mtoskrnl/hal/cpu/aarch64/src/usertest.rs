// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! mtoskrnl-ex's user-mode self-test, in this architecture's code.

use core::arch::global_asm;

// The stand-in mtos.dll's code, entered as LdrInitializeThunk with x0 =
// MtStartupInfo and x1 = the exe's base. It exits with 42 if every step
// works, else with the number of the step that failed (kept in x21). The
// last part leaves a thread blocked forever in MtWaitAddress for
// MtExitProcess to kill. Calls: x8 = nr, x0-x5 arguments, status in w0.
global_asm!(
    ".pushsection .rodata.mtos_usertest, \"a\"",
    ".global mtos_usertest_start",
    "mtos_usertest_start:",
    "mov x19, x0",
    "mov x20, x1",
    // argc 2: spin in MtQueryTime(NULL, NULL) until killed.
    "ldr w9, [x19, #20]",
    "cmp w9, #2",
    "b.eq 40f",
    // 1: startup info: version, argc, argv[0] == "test".
    "mov x21, #1",
    "ldr w9, [x19]",
    "cmp w9, #1",
    "b.ne 90f",
    "ldr w9, [x19, #20]",
    "cmp w9, #1",
    "b.ne 90f",
    "ldr x9, [x19, #24]",
    "ldr x10, [x9, #8]",
    "cmp x10, #4",
    "b.ne 90f",
    "ldr x9, [x9]",
    "ldr w10, [x9]",
    "movz w11, #0x6574",
    "movk w11, #0x7473, lsl #16",
    "cmp w10, w11",
    "b.ne 90f",
    // 2: the exe is mapped at x1.
    "mov x21, #2",
    "ldr w10, [x20]",
    "movz w11, #0x457f",
    "movk w11, #0x464c, lsl #16",
    "cmp w10, w11",
    "b.ne 90f",
    // 3: MtCreateSection(4096, R|W, MTOS_INVALID_FID, &sec).
    "sub sp, sp, #64",
    "mov x0, #4096",
    "mov x1, #3",
    "mov w2, #0xffffffff",
    "mov x3, sp",
    "mov x8, #32",
    "svc #0",
    "mov x21, #3",
    "cbnz w0, 90f",
    // 4: MtMapView(sec, 0, 4096, R|W, NULL, &va), then use it.
    "ldr x0, [sp]",
    "mov x1, #0",
    "mov x2, #4096",
    "mov x3, #3",
    "mov x4, #0",
    "add x5, sp, #8",
    "mov x8, #33",
    "svc #0",
    "mov x21, #4",
    "cbnz w0, 90f",
    "ldr x22, [sp, #8]",
    "mov w9, #1234",
    "str w9, [x22]",
    "ldr w10, [x22]",
    "cmp w10, w9",
    "b.ne 90f",
    "str wzr, [x22]",
    // 6: MtCreateThread(exit 7) and MtWaitThread on it.
    "adr x0, 20f",
    "mov x1, x22",
    "mov x2, #0",
    "add x3, sp, #16",
    "mov x8, #24",
    "svc #0",
    "mov x21, #6",
    "cbnz w0, 90f",
    "ldr x0, [sp, #16]",
    "mov x1, #-1",
    "add x2, sp, #24",
    "mov x8, #25",
    "svc #0",
    "mov x21, #7",
    "cbnz w0, 90f",
    "ldr w9, [sp, #24]",
    "cmp w9, #7",
    "b.ne 90f",
    // 8: a thread that blocks forever, given 20 ms to get there.
    "adr x0, 30f",
    "mov x1, x22",
    "mov x2, #0",
    "add x3, sp, #32",
    "mov x8, #24",
    "svc #0",
    "mov x21, #8",
    "cbnz w0, 90f",
    "add x0, x22, #8",
    "mov x1, #0",
    "mov x2, #0",
    "movz x3, #0x2d00",
    "movk x3, #0x131, lsl #16",
    "mov x8, #29",
    "svc #0",
    "mov x21, #42",
    "90:",
    "mov x0, x21",
    "mov x8, #23",
    "svc #0",
    "udf #0",
    "20:",
    "mov x0, #7",
    "mov x8, #26",
    "svc #0",
    "udf #0",
    "30:",
    "mov x19, x0",
    "31:",
    "mov x0, x19",
    "mov x1, #0",
    "mov x2, #0",
    "mov x3, #-1",
    "mov x8, #29",
    "svc #0",
    "b 31b",
    "40:",
    "mov x0, #0",
    "mov x1, #0",
    "mov x8, #37",
    "svc #0",
    "b 40b",
    ".global mtos_usertest_end",
    "mtos_usertest_end:",
    ".popsection",
);

unsafe extern "C" {
    static mtos_usertest_start: u8;
    static mtos_usertest_end: u8;
}

/// The test, a stand-in mtos.dll's whole code.
pub fn user_test() -> &'static [u8] {
    // SAFETY: the two symbols bracket the test code assembled above.
    unsafe {
        let s = &raw const mtos_usertest_start;
        let e = &raw const mtos_usertest_end;
        core::slice::from_raw_parts(s, e.offset_from(s) as usize)
    }
}

/// An instruction that traps in user mode: the test exe's code, which
/// never runs.
pub const USER_UNDEF: &[u8] = &[0, 0, 0, 0];
