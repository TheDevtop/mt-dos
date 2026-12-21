// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stable C ABI between mtoskrnl-drv and Ring 0 sys-*.sys drivers.
//!
//! IRQL contract:
//! - DriverVtable on_msg, on_flush, on_reply and on_unload run at Passive
//!   and may sleep and allocate pageable pool.
//! - A registered isr runs at Device; a registered dpc at Dispatch. Neither
//!   may block or touch pageable pool.
//! - HostApi::reply_msg may be called at Passive or Dispatch.
//!
//! Every u32 return is a MtStatus. Port I/O returns MTOS_ERR_UNSUPPORTED on
//! aarch64 and MTOS_ERR_ACCESS for ports outside the driver's allowlist.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use core::ffi::c_void;

pub use base_abi::MtStatus;

pub const KDRV_ABI_VERSION: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ByteSlice {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciAddr {
    pub seg: u16,
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

pub type IsrFn = extern "C" fn(drv_ctx: *mut c_void) -> bool;
pub type DpcFn = extern "C" fn(drv_ctx: *mut c_void);

#[repr(C)]
pub struct HostApi {
    pub abi_version: u32,
    pub driver_id: u32,
    pub host_ctx: *mut c_void,

    pub alloc: extern "C" fn(ctx: *mut c_void, size: usize, align: usize, non_paged: bool) -> *mut u8,
    pub dealloc: extern "C" fn(ctx: *mut c_void, ptr: *mut u8, size: usize, align: usize),
    pub map_mmio: extern "C" fn(ctx: *mut c_void, phys: u64, len: usize, out_va: *mut *mut u8) -> u32,
    pub unmap_mmio: extern "C" fn(ctx: *mut c_void, va: *mut u8, len: usize) -> u32,
    pub alloc_dma: extern "C" fn(
        ctx: *mut c_void,
        len: usize,
        align: usize,
        max_phys: u64,
        out_phys: *mut u64,
        out_va: *mut *mut u8,
    ) -> u32,
    pub dealloc_dma: extern "C" fn(ctx: *mut c_void, phys: u64, va: *mut u8, len: usize) -> u32,
    pub dma_sync: extern "C" fn(ctx: *mut c_void, va: *mut u8, len: usize, to_device: bool) -> u32,

    pub port_read_u8: extern "C" fn(ctx: *mut c_void, port: u16, out_val: *mut u8) -> u32,
    pub port_write_u8: extern "C" fn(ctx: *mut c_void, port: u16, val: u8) -> u32,

    pub pci_find: extern "C" fn(
        ctx: *mut c_void,
        class_code: u32,
        class_mask: u32,
        index: u32,
        out_addr: *mut PciAddr,
    ) -> u32,
    pub pci_read_cfg: extern "C" fn(ctx: *mut c_void, addr: PciAddr, offset: u16, width: u8, out_val: *mut u32) -> u32,
    pub pci_write_cfg: extern "C" fn(ctx: *mut c_void, addr: PciAddr, offset: u16, width: u8, val: u32) -> u32,

    pub register_irq: extern "C" fn(ctx: *mut c_void, irq: u32, isr: IsrFn, dpc: DpcFn, drv_ctx: *mut c_void) -> u32,

    pub publish_endpoint: extern "C" fn(ctx: *mut c_void, name: ByteSlice, out_chan: *mut u64) -> u32,
    pub reply_msg: extern "C" fn(ctx: *mut c_void, chan: u64, tag: u16, msg: ByteSlice) -> u32,
    pub open_channel: extern "C" fn(ctx: *mut c_void, srv_name: ByteSlice, out_chan: *mut u64) -> u32,
    pub send_msg: extern "C" fn(ctx: *mut c_void, chan: u64, tag: u16, msg: ByteSlice) -> u32,

    pub query_time: extern "C" fn(ctx: *mut c_void, out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> u32,
    pub sleep_ms: extern "C" fn(ctx: *mut c_void, ms: u32),
    pub yield_thread: extern "C" fn(ctx: *mut c_void),
    pub log: extern "C" fn(ctx: *mut c_void, level: u8, text: ByteSlice),
    /// From Passive or Dispatch (a DPC): has the kernel call on_wake soon
    /// on a thread of its own, at Passive.
    pub wake: extern "C" fn(ctx: *mut c_void),
    /// Memory BAR bar (0-5) of addr as a CPU physical address, for
    /// map_mmio: PCI and CPU addresses differ on some platforms.
    pub pci_bar: extern "C" fn(ctx: *mut c_void, addr: PciAddr, bar: u8, out_phys: *mut u64) -> u32,
}

#[repr(C)]
pub struct DriverVtable {
    pub abi_version: u32,
    pub drv_ctx: *mut c_void,
    pub on_msg: extern "C" fn(drv_ctx: *mut c_void, client: u64, chan: u64, tag: u16, req: ByteSlice),
    pub on_flush: extern "C" fn(drv_ctx: *mut c_void, chan: u64, old_tag: u16),
    pub on_reply: extern "C" fn(drv_ctx: *mut c_void, chan: u64, tag: u16, resp: ByteSlice),
    pub on_unload: extern "C" fn(drv_ctx: *mut c_void) -> u32,
    /// At Passive, after the driver called wake.
    pub on_wake: extern "C" fn(drv_ctx: *mut c_void),
}

/// mt_driver_entry, located through the entry_offset of the MT_KIND_SYS note.
pub type DriverEntryFn = extern "C" fn(host: *const HostApi, cfg: ByteSlice, out_vtable: *mut DriverVtable) -> u32;
