// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! mtoskrnl-ex's user-mode self-test, in this architecture's code.

use core::arch::global_asm;

// The stand-in mtos.dll's code, entered as LdrInitializeThunk with rdi =
// MtStartupInfo and rsi = the exe's base. It exits with 42 if every step
// works, else with the number of the step that failed. The last part
// leaves a thread blocked forever in MtWaitAddress for MtExitProcess
// to kill.
global_asm!(
    ".pushsection .rodata.mtos_usertest, \"a\"",
    ".global mtos_usertest_start",
    "mtos_usertest_start:",
    "mov r12, rdi",
    "mov r13, rsi",
    // argc 2: spin in MtQueryTime(NULL, NULL) until killed.
    "cmp dword ptr [r12 + 20], 2",
    "je 40f",
    // 1: startup info: version, argc, argv[0] == "test".
    "mov edi, 1",
    "cmp dword ptr [r12], 1",
    "jne 90f",
    "cmp dword ptr [r12 + 20], 1",
    "jne 90f",
    "mov rax, [r12 + 24]",
    "cmp qword ptr [rax + 8], 4",
    "jne 90f",
    "mov rax, [rax]",
    "cmp dword ptr [rax], 0x74736574",
    "jne 90f",
    // 2: the exe is mapped at rsi.
    "mov edi, 2",
    "cmp dword ptr [r13], 0x464c457f",
    "jne 90f",
    // 3: MtCreateSection(4096, R|W, MTOS_INVALID_FID, &sec).
    "sub rsp, 64",
    "mov edi, 4096",
    "mov esi, 3",
    "mov edx, 0xffffffff",
    "lea r10, [rsp]",
    "mov eax, 32",
    "syscall",
    "mov edi, 3",
    "test eax, eax",
    "jnz 90f",
    // 4: MtMapView(sec, 0, 4096, R|W, NULL, &va), then use it.
    "mov rdi, [rsp]",
    "xor esi, esi",
    "mov edx, 4096",
    "mov r10d, 3",
    "xor r8d, r8d",
    "lea r9, [rsp + 8]",
    "mov eax, 33",
    "syscall",
    "mov edi, 4",
    "test eax, eax",
    "jnz 90f",
    "mov rbx, [rsp + 8]",
    "mov dword ptr [rbx], 1234",
    "cmp dword ptr [rbx], 1234",
    "jne 90f",
    "mov dword ptr [rbx], 0",
    // 6: MtCreateThread(exit 7) and MtWaitThread on it.
    "lea rdi, [rip + 20f]",
    "mov rsi, rbx",
    "xor edx, edx",
    "lea r10, [rsp + 16]",
    "mov eax, 24",
    "syscall",
    "mov edi, 6",
    "test eax, eax",
    "jnz 90f",
    "mov rdi, [rsp + 16]",
    "mov rsi, -1",
    "lea rdx, [rsp + 24]",
    "mov eax, 25",
    "syscall",
    "mov edi, 7",
    "test eax, eax",
    "jnz 90f",
    "cmp dword ptr [rsp + 24], 7",
    "jne 90f",
    // 8: a thread that blocks forever, given 20 ms to get there.
    "lea rdi, [rip + 30f]",
    "mov rsi, rbx",
    "xor edx, edx",
    "lea r10, [rsp + 32]",
    "mov eax, 24",
    "syscall",
    "mov edi, 8",
    "test eax, eax",
    "jnz 90f",
    "lea rdi, [rbx + 8]",
    "xor esi, esi",
    "xor edx, edx",
    "mov r10d, 20000000",
    "mov eax, 29",
    "syscall",
    "mov edi, 42",
    "90:",
    "mov eax, 23",
    "syscall",
    "ud2",
    "20:",
    "mov edi, 7",
    "mov eax, 26",
    "syscall",
    "ud2",
    "30:",
    "mov r12, rdi",
    "31:",
    "mov rdi, r12",
    "xor esi, esi",
    "xor edx, edx",
    "mov r10, -1",
    "mov eax, 29",
    "syscall",
    "jmp 31b",
    "40:",
    "xor edi, edi",
    "xor esi, esi",
    "mov eax, 37",
    "syscall",
    "jmp 40b",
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
pub const USER_UNDEF: &[u8] = &[0x0f, 0x0b];
