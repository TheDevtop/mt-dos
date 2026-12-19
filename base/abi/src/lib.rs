// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![forbid(unsafe_code)]

pub type DosStatus = u32;

pub const DOS_OK: DosStatus = 0;
pub const DOS_ERR_INVALID_ARG: DosStatus = 1;
pub const DOS_ERR_NOT_FOUND: DosStatus = 2;
pub const DOS_ERR_NOT_DIR: DosStatus = 3;
pub const DOS_ERR_IS_DIR: DosStatus = 4;
pub const DOS_ERR_ACCESS: DosStatus = 5;
pub const DOS_ERR_BUSY: DosStatus = 6;
pub const DOS_ERR_EXISTS: DosStatus = 7;
pub const DOS_ERR_NO_MEM: DosStatus = 8;
pub const DOS_ERR_IO: DosStatus = 9;
pub const DOS_ERR_BROKEN_PIPE: DosStatus = 10;
pub const DOS_ERR_TIMEOUT: DosStatus = 11;
pub const DOS_ERR_CANCELLED: DosStatus = 12;
pub const DOS_ERR_UNSUPPORTED: DosStatus = 13;
pub const DOS_ERR_BAD_FORMAT: DosStatus = 14;
pub const DOS_ERR_ABI_MISMATCH: DosStatus = 15;
pub const DOS_ERR_UNLOADING: DosStatus = 16;
pub const DOS_ERR_WOULD_BLOCK: DosStatus = 17;
pub const DOS_ERR_BUFFER_TOO_SMALL: DosStatus = 18;

pub const DOS_API_VERSION: u32 = 1;
pub const DOS_INVALID_FID: u32 = 0xFFFF_FFFF;
pub const DOS_NO_TAG: u16 = 0xFFFF;

pub const DOS_TIMEOUT_POLL: u64 = 0;
pub const DOS_TIMEOUT_INFINITE: u64 = u64::MAX;

pub const DOS_CAP_LOAD_DRV: u32 = 1 << 0;
pub const DOS_CAP_MOUNT: u32 = 1 << 1;
pub const DOS_CAP_SPAWN: u32 = 1 << 2;
pub const DOS_CAP_HW_ACCESS: u32 = 1 << 3;
pub const DOS_CAP_ALL: u32 = 0x0F;

pub const DOS_NS_SHARE: u32 = 0;
pub const DOS_NS_COPY: u32 = 1;
pub const DOS_NS_CLEAN: u32 = 2;

pub const DOS_BIND_REPLACE: u32 = 0;
pub const DOS_BIND_BEFORE: u32 = 1;
pub const DOS_BIND_AFTER: u32 = 2;
pub const DOS_BIND_CREATE: u32 = 0x10;

pub const DOS_PIPE_STREAM: u32 = 0;
pub const DOS_PIPE_MSG: u32 = 1;

pub const DOS_SHUT_READ: u32 = 1;
pub const DOS_SHUT_WRITE: u32 = 2;
pub const DOS_SHUT_BOTH: u32 = 3;

// DosUnloadDriver flags.
pub const DOS_UNLOAD_FORCE: u32 = 1 << 0;

pub const DOS_WAIT_PRIVATE: u32 = 0;
pub const DOS_WAIT_SHARED: u32 = 1;

// Section and view protection. W and X never go together (W^X).
pub const DOS_PROT_READ: u32 = 1 << 0;
pub const DOS_PROT_WRITE: u32 = 1 << 1;
pub const DOS_PROT_EXEC: u32 = 1 << 2;

/// dos.h DosStr / DosBuf: a pointer and a length, never NUL-terminated.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosStr {
    pub ptr: usize,
    pub len: usize,
}

/// dos.h DosBuf: bytes the kernel or dos.dll only reads.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosBuf {
    pub ptr: usize,
    pub len: usize,
}

/// dos.h DosMutBuf: bytes the kernel or dos.dll fills in.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosMutBuf {
    pub ptr: usize,
    pub len: usize,
}

/// dos.h DosQid: 16 bytes in memory (13 packed on the wire).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosQid {
    pub kind: u8,
    pub _pad: [u8; 3],
    pub version: u32,
    pub path: u64,
}

/// dos.h DosStartupInfo, as the kernel lays it out in a new process.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosStartupInfo {
    pub abi_version: u32,
    pub flags: u32,
    pub stdin_fid: u32,
    pub stdout_fid: u32,
    pub stderr_fid: u32,
    pub argc: u32,
    pub argv: usize,
    pub cwd: DosStr,
    pub cap_mask: u32,
    pub reserved0: u32,
}

/// The argument block of DOS_SYS_CREATE, the one trap needing more than
/// the six argument registers: its address is the only argument.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosCreateArgs {
    pub dir_fid: u32,
    pub mode: u8,
    pub kind: u8,
    pub _pad: u16,
    pub name: DosStr,
    pub out_fid: usize,
    pub out_qid: usize,
    pub out_iounit: usize,
}

const _: () = assert!(core::mem::size_of::<DosQid>() == 16);
const _: () = assert!(core::mem::size_of::<DosStartupInfo>() == 56);
const _: () = assert!(core::mem::size_of::<DosCreateArgs>() == 48);

// DosCompletion.op
pub const DOS_OP_READ: u8 = 1;
pub const DOS_OP_WRITE: u8 = 2;

/// One async completion as DosWaitMany returns it (dos.h DosCompletion).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosCompletion {
    pub tag: u16,
    pub op: u8,
    pub flags: u8,
    pub status: DosStatus,
    pub user_data: u64,
    pub bytes: u64,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<DosCompletion>() == 32);

// PT_NOTE vendor name and n_type tags (mtdos-design.md §7.2).
pub const MT_NOTE_NAME: &[u8; 7] = b"MT-DOS\0";
pub const MT_KIND_EXE: u32 = 0x4D54_0001;
pub const MT_KIND_DLL: u32 = 0x4D54_0002;
pub const MT_KIND_SYS: u32 = 0x4D54_0003;
pub const MT_KIND_KRNL: u32 = 0x4D54_0004;

pub const MT_EXE_DRIVER_SERVER: u32 = 1 << 0;
pub const MT_EXE_CONSOLE: u32 = 1 << 1;

// Kernel trap numbers, in dos.h v1 declaration order. DosAbort uses
// DOS_SYS_EXIT_PROCESS directly; Ldr* and DosHeap* never trap.
pub const DOS_SYS_BIND: u32 = 1;
pub const DOS_SYS_MOUNT: u32 = 2;
pub const DOS_SYS_POST_SRV: u32 = 3;
pub const DOS_SYS_WALK: u32 = 4;
pub const DOS_SYS_OPEN: u32 = 5;
pub const DOS_SYS_CREATE: u32 = 6;
pub const DOS_SYS_READ: u32 = 7;
pub const DOS_SYS_WRITE: u32 = 8;
pub const DOS_SYS_STAT: u32 = 9;
pub const DOS_SYS_WSTAT: u32 = 10;
pub const DOS_SYS_REMOVE: u32 = 11;
pub const DOS_SYS_CLUNK: u32 = 12;
pub const DOS_SYS_PIPE: u32 = 13;
pub const DOS_SYS_SHUTDOWN: u32 = 14;
pub const DOS_SYS_SET_CWD: u32 = 15;
pub const DOS_SYS_GET_CWD: u32 = 16;
pub const DOS_SYS_READ_ASYNC: u32 = 17;
pub const DOS_SYS_WRITE_ASYNC: u32 = 18;
pub const DOS_SYS_FLUSH: u32 = 19;
pub const DOS_SYS_WAIT_MANY: u32 = 20;
pub const DOS_SYS_CREATE_PROCESS: u32 = 21;
pub const DOS_SYS_WAIT_PROCESS: u32 = 22;
pub const DOS_SYS_EXIT_PROCESS: u32 = 23;
pub const DOS_SYS_CREATE_THREAD: u32 = 24;
pub const DOS_SYS_WAIT_THREAD: u32 = 25;
pub const DOS_SYS_EXIT_THREAD: u32 = 26;
pub const DOS_SYS_CLOSE_HANDLE: u32 = 27;
pub const DOS_SYS_SET_THREAD_POINTER: u32 = 28;
pub const DOS_SYS_WAIT_ADDRESS: u32 = 29;
pub const DOS_SYS_WAKE_ADDRESS: u32 = 30;
pub const DOS_SYS_RESERVE_RANGE: u32 = 31;
pub const DOS_SYS_CREATE_SECTION: u32 = 32;
pub const DOS_SYS_MAP_VIEW: u32 = 33;
pub const DOS_SYS_UNMAP_VIEW: u32 = 34;
pub const DOS_SYS_PROTECT_VIEW: u32 = 35;
pub const DOS_SYS_MAP_RING: u32 = 36;
pub const DOS_SYS_QUERY_TIME: u32 = 37;
pub const DOS_SYS_GET_RANDOM: u32 = 38;
pub const DOS_SYS_LOAD_DRIVER: u32 = 39;
pub const DOS_SYS_UNLOAD_DRIVER: u32 = 40;
