// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![forbid(unsafe_code)]

pub type MtStatus = u32;

pub const MTOS_OK: MtStatus = 0;
pub const MTOS_ERR_INVALID_ARG: MtStatus = 1;
pub const MTOS_ERR_NOT_FOUND: MtStatus = 2;
pub const MTOS_ERR_NOT_DIR: MtStatus = 3;
pub const MTOS_ERR_IS_DIR: MtStatus = 4;
pub const MTOS_ERR_ACCESS: MtStatus = 5;
pub const MTOS_ERR_BUSY: MtStatus = 6;
pub const MTOS_ERR_EXISTS: MtStatus = 7;
pub const MTOS_ERR_NO_MEM: MtStatus = 8;
pub const MTOS_ERR_IO: MtStatus = 9;
pub const MTOS_ERR_BROKEN_PIPE: MtStatus = 10;
pub const MTOS_ERR_TIMEOUT: MtStatus = 11;
pub const MTOS_ERR_CANCELLED: MtStatus = 12;
pub const MTOS_ERR_UNSUPPORTED: MtStatus = 13;
pub const MTOS_ERR_BAD_FORMAT: MtStatus = 14;
pub const MTOS_ERR_ABI_MISMATCH: MtStatus = 15;
pub const MTOS_ERR_UNLOADING: MtStatus = 16;
pub const MTOS_ERR_WOULD_BLOCK: MtStatus = 17;
pub const MTOS_ERR_BUFFER_TOO_SMALL: MtStatus = 18;

pub const MTOS_API_VERSION: u32 = 1;
pub const MTOS_INVALID_FID: u32 = 0xFFFF_FFFF;
pub const MTOS_NO_TAG: u16 = 0xFFFF;

pub const MTOS_TIMEOUT_POLL: u64 = 0;
pub const MTOS_TIMEOUT_INFINITE: u64 = u64::MAX;

pub const MTOS_CAP_LOAD_DRV: u32 = 1 << 0;
pub const MTOS_CAP_MOUNT: u32 = 1 << 1;
pub const MTOS_CAP_SPAWN: u32 = 1 << 2;
pub const MTOS_CAP_HW_ACCESS: u32 = 1 << 3;
pub const MTOS_CAP_ALL: u32 = 0x0F;

pub const MTOS_NS_SHARE: u32 = 0;
pub const MTOS_NS_COPY: u32 = 1;
pub const MTOS_NS_CLEAN: u32 = 2;

pub const MTOS_BIND_REPLACE: u32 = 0;
pub const MTOS_BIND_BEFORE: u32 = 1;
pub const MTOS_BIND_AFTER: u32 = 2;
pub const MTOS_BIND_CREATE: u32 = 0x10;

pub const MTOS_PIPE_STREAM: u32 = 0;
pub const MTOS_PIPE_MSG: u32 = 1;

pub const MTOS_SHUT_READ: u32 = 1;
pub const MTOS_SHUT_WRITE: u32 = 2;
pub const MTOS_SHUT_BOTH: u32 = 3;

// MtUnloadDriver flags.
pub const MTOS_UNLOAD_FORCE: u32 = 1 << 0;

pub const MTOS_WAIT_PRIVATE: u32 = 0;
pub const MTOS_WAIT_SHARED: u32 = 1;

// Section and view protection. W and X never go together (W^X).
pub const MTOS_PROT_READ: u32 = 1 << 0;
pub const MTOS_PROT_WRITE: u32 = 1 << 1;
pub const MTOS_PROT_EXEC: u32 = 1 << 2;

/// mtos.h MtStr / MtBuf: a pointer and a length, never NUL-terminated.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtStr {
    pub ptr: usize,
    pub len: usize,
}

/// mtos.h MtBuf: bytes the kernel or mtos.dll only reads.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtBuf {
    pub ptr: usize,
    pub len: usize,
}

/// mtos.h MtMutBuf: bytes the kernel or mtos.dll fills in.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtMutBuf {
    pub ptr: usize,
    pub len: usize,
}

/// mtos.h MtQid: 16 bytes in memory (13 packed on the wire).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtQid {
    pub kind: u8,
    pub _pad: [u8; 3],
    pub version: u32,
    pub path: u64,
}

/// mtos.h MtStartupInfo, as the kernel lays it out in a new process.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtStartupInfo {
    pub abi_version: u32,
    pub flags: u32,
    pub stdin_fid: u32,
    pub stdout_fid: u32,
    pub stderr_fid: u32,
    pub argc: u32,
    pub argv: usize,
    pub cwd: MtStr,
    pub cap_mask: u32,
    pub reserved0: u32,
}

/// The argument block of MTOS_SYS_CREATE, the one trap needing more than
/// the six argument registers: its address is the only argument.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtCreateArgs {
    pub dir_fid: u32,
    pub mode: u8,
    pub kind: u8,
    pub _pad: u16,
    pub name: MtStr,
    pub out_fid: usize,
    pub out_qid: usize,
    pub out_iounit: usize,
}

const _: () = assert!(core::mem::size_of::<MtQid>() == 16);
const _: () = assert!(core::mem::size_of::<MtStartupInfo>() == 56);
const _: () = assert!(core::mem::size_of::<MtCreateArgs>() == 48);

// MtCompletion.op
pub const MTOS_OP_READ: u8 = 1;
pub const MTOS_OP_WRITE: u8 = 2;

/// One async completion as MtWaitMany returns it (mtos.h MtCompletion).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MtCompletion {
    pub tag: u16,
    pub op: u8,
    pub flags: u8,
    pub status: MtStatus,
    pub user_data: u64,
    pub bytes: u64,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<MtCompletion>() == 32);

// PT_NOTE vendor name and n_type tags (mtos-design.md §7.2).
pub const MT_NOTE_NAME: &[u8; 5] = b"MTOS\0";
pub const MT_KIND_EXE: u32 = 0x4D54_0001;
pub const MT_KIND_DLL: u32 = 0x4D54_0002;
pub const MT_KIND_SYS: u32 = 0x4D54_0003;
pub const MT_KIND_KRNL: u32 = 0x4D54_0004;

pub const MT_EXE_DRIVER_SERVER: u32 = 1 << 0;
pub const MT_EXE_CONSOLE: u32 = 1 << 1;

// Kernel trap numbers, in mtos.h v1 declaration order. MtAbort uses
// MTOS_SYS_EXIT_PROCESS directly; Ldr* and MtHeap* never trap.
pub const MTOS_SYS_BIND: u32 = 1;
pub const MTOS_SYS_MOUNT: u32 = 2;
pub const MTOS_SYS_POST_SRV: u32 = 3;
pub const MTOS_SYS_WALK: u32 = 4;
pub const MTOS_SYS_OPEN: u32 = 5;
pub const MTOS_SYS_CREATE: u32 = 6;
pub const MTOS_SYS_READ: u32 = 7;
pub const MTOS_SYS_WRITE: u32 = 8;
pub const MTOS_SYS_STAT: u32 = 9;
pub const MTOS_SYS_WSTAT: u32 = 10;
pub const MTOS_SYS_REMOVE: u32 = 11;
pub const MTOS_SYS_CLUNK: u32 = 12;
pub const MTOS_SYS_PIPE: u32 = 13;
pub const MTOS_SYS_SHUTDOWN: u32 = 14;
pub const MTOS_SYS_SET_CWD: u32 = 15;
pub const MTOS_SYS_GET_CWD: u32 = 16;
pub const MTOS_SYS_READ_ASYNC: u32 = 17;
pub const MTOS_SYS_WRITE_ASYNC: u32 = 18;
pub const MTOS_SYS_FLUSH: u32 = 19;
pub const MTOS_SYS_WAIT_MANY: u32 = 20;
pub const MTOS_SYS_CREATE_PROCESS: u32 = 21;
pub const MTOS_SYS_WAIT_PROCESS: u32 = 22;
pub const MTOS_SYS_EXIT_PROCESS: u32 = 23;
pub const MTOS_SYS_CREATE_THREAD: u32 = 24;
pub const MTOS_SYS_WAIT_THREAD: u32 = 25;
pub const MTOS_SYS_EXIT_THREAD: u32 = 26;
pub const MTOS_SYS_CLOSE_HANDLE: u32 = 27;
pub const MTOS_SYS_SET_THREAD_POINTER: u32 = 28;
pub const MTOS_SYS_WAIT_ADDRESS: u32 = 29;
pub const MTOS_SYS_WAKE_ADDRESS: u32 = 30;
pub const MTOS_SYS_RESERVE_RANGE: u32 = 31;
pub const MTOS_SYS_CREATE_SECTION: u32 = 32;
pub const MTOS_SYS_MAP_VIEW: u32 = 33;
pub const MTOS_SYS_UNMAP_VIEW: u32 = 34;
pub const MTOS_SYS_PROTECT_VIEW: u32 = 35;
pub const MTOS_SYS_MAP_RING: u32 = 36;
pub const MTOS_SYS_QUERY_TIME: u32 = 37;
pub const MTOS_SYS_GET_RANDOM: u32 = 38;
pub const MTOS_SYS_LOAD_DRIVER: u32 = 39;
pub const MTOS_SYS_UNLOAD_DRIVER: u32 = 40;
// Ring 3 drivers' hardware access (MTOS_CAP_HW_ACCESS, 32A).
pub const MTOS_SYS_MAP_DEVICE: u32 = 41;
pub const MTOS_SYS_ALLOC_DMA: u32 = 42;
pub const MTOS_SYS_SYNC_DMA: u32 = 43;
