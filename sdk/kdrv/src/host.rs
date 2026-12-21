// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The kernel's HostApi as safe calls. Every pointer the kernel hands back
//! (MMIO, DMA) is checked against its records when given back, so passing
//! a wrong one fails rather than corrupts.

use core::ffi::c_void;
use core::ptr;

use base_abi::{MTOS_OK, MtStatus};
use base_kabi::{ByteSlice, HostApi, PciAddr};

/// The kernel, as given to mt_driver_entry. It stays valid while the
/// driver is loaded.
#[derive(Clone, Copy)]
pub struct Host(pub(crate) &'static HostApi);

// SAFETY: the kernel's HostApi calls may be made from any thread; its
// raw host_ctx is only ever passed back to them.
unsafe impl Send for Host {}
// SAFETY: as for Send.
unsafe impl Sync for Host {}

fn ok(r: u32) -> Result<(), MtStatus> {
    if r == MTOS_OK { Ok(()) } else { Err(r) }
}

fn bytes(b: &[u8]) -> ByteSlice {
    ByteSlice { ptr: b.as_ptr(), len: b.len() }
}

impl Host {
    pub fn log(&self, text: &str) {
        (self.0.log)(self.0.host_ctx, 0, bytes(text.as_bytes()));
    }

    pub fn map_mmio(&self, phys: u64, len: usize) -> Result<*mut u8, MtStatus> {
        let mut va = ptr::null_mut();
        ok((self.0.map_mmio)(self.0.host_ctx, phys, len, &mut va))?;
        Ok(va)
    }

    pub fn unmap_mmio(&self, va: *mut u8, len: usize) -> Result<(), MtStatus> {
        ok((self.0.unmap_mmio)(self.0.host_ctx, va, len))
    }

    /// len bytes of zeroed, physically contiguous memory: (phys, va).
    pub fn alloc_dma(&self, len: usize, align: usize, max_phys: u64) -> Result<(u64, *mut u8), MtStatus> {
        let (mut pa, mut va) = (0, ptr::null_mut());
        ok((self.0.alloc_dma)(self.0.host_ctx, len, align, max_phys, &mut pa, &mut va))?;
        Ok((pa, va))
    }

    pub fn dealloc_dma(&self, phys: u64, va: *mut u8, len: usize) -> Result<(), MtStatus> {
        ok((self.0.dealloc_dma)(self.0.host_ctx, phys, va, len))
    }

    pub fn dma_sync(&self, va: *mut u8, len: usize, to_device: bool) -> Result<(), MtStatus> {
        ok((self.0.dma_sync)(self.0.host_ctx, va, len, to_device))
    }

    /// Only ports given to MtLoadDriver; amd64 only.
    pub fn port_read_u8(&self, port: u16) -> Result<u8, MtStatus> {
        let mut v = 0;
        ok((self.0.port_read_u8)(self.0.host_ctx, port, &mut v))?;
        Ok(v)
    }

    pub fn port_write_u8(&self, port: u16, val: u8) -> Result<(), MtStatus> {
        ok((self.0.port_write_u8)(self.0.host_ctx, port, val))
    }

    /// The index'th PCI function whose class code matches class under mask.
    pub fn pci_find(&self, class: u32, mask: u32, index: u32) -> Result<PciAddr, MtStatus> {
        let mut a = PciAddr { seg: 0, bus: 0, dev: 0, func: 0 };
        ok((self.0.pci_find)(self.0.host_ctx, class, mask, index, &mut a))?;
        Ok(a)
    }

    pub fn pci_read_cfg(&self, addr: PciAddr, offset: u16, width: u8) -> Result<u32, MtStatus> {
        let mut v = 0;
        ok((self.0.pci_read_cfg)(self.0.host_ctx, addr, offset, width, &mut v))?;
        Ok(v)
    }

    pub fn pci_write_cfg(&self, addr: PciAddr, offset: u16, width: u8, val: u32) -> Result<(), MtStatus> {
        ok((self.0.pci_write_cfg)(self.0.host_ctx, addr, offset, width, val))
    }

    /// Memory BAR bar of addr as a physical address to map_mmio.
    pub fn pci_bar(&self, addr: PciAddr, bar: u8) -> Result<u64, MtStatus> {
        let mut pa = 0;
        ok((self.0.pci_bar)(self.0.host_ctx, addr, bar, &mut pa))?;
        Ok(pa)
    }

    /// Lists the driver's endpoint as \srv\<name>; returns its channel.
    pub fn publish(&self, name: &str) -> Result<u64, MtStatus> {
        let mut chan = 0;
        ok((self.0.publish_endpoint)(self.0.host_ctx, bytes(name.as_bytes()), &mut chan))?;
        Ok(chan)
    }

    /// Answers request tag on one of the driver's own channels.
    pub fn reply(&self, chan: u64, tag: u16, msg: &[u8]) -> Result<(), MtStatus> {
        ok((self.0.reply_msg)(self.0.host_ctx, chan, tag, bytes(msg)))
    }

    /// The channel behind \srv\<name>, to send requests on.
    pub fn open(&self, name: &str) -> Result<u64, MtStatus> {
        let mut chan = 0;
        ok((self.0.open_channel)(self.0.host_ctx, bytes(name.as_bytes()), &mut chan))?;
        Ok(chan)
    }

    /// Sends a whole request with the driver's own fids and tag.
    pub fn send(&self, chan: u64, tag: u16, msg: &[u8]) -> Result<(), MtStatus> {
        ok((self.0.send_msg)(self.0.host_ctx, chan, tag, bytes(msg)))
    }

    /// (monotonic ns, unix ns).
    pub fn time(&self) -> (u64, u64) {
        let (mut mono, mut unix) = (0, 0);
        let _ = (self.0.query_time)(self.0.host_ctx, &mut mono, &mut unix);
        (mono, unix)
    }

    pub fn sleep_ms(&self, ms: u32) {
        (self.0.sleep_ms)(self.0.host_ctx, ms);
    }

    pub fn yield_now(&self) {
        (self.0.yield_thread)(self.0.host_ctx);
    }

    /// Runs isr at Device on every interrupt of ISA irq; when it returns
    /// true the driver's parked requests are served again soon, at
    /// Passive. isr may touch only lock-free state.
    pub fn register_irq(&self, irq: u32, isr: fn() -> bool) -> Result<(), MtStatus> {
        ok((self.0.register_irq)(self.0.host_ctx, irq, isr_tramp, dpc_tramp, isr as *mut c_void))
    }

    /// From Passive or a DPC: serve the parked requests again soon.
    pub fn wake(&self) {
        (self.0.wake)(self.0.host_ctx);
    }
}

extern "C" fn isr_tramp(ctx: *mut c_void) -> bool {
    // SAFETY: register_irq passed a fn() -> bool as ctx.
    let isr = unsafe { core::mem::transmute::<*mut c_void, fn() -> bool>(ctx) };
    isr()
}

extern "C" fn dpc_tramp(_: *mut c_void) {
    if let Some(h) = crate::host() {
        h.wake();
    }
}
