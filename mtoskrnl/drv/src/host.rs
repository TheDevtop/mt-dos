// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! HostApi (base-kabi v1): the C functions a driver calls, each finding
//! its Driver through host_ctx and recording what it hands out.

use alloc::alloc::{alloc_zeroed, dealloc as free};
use alloc::collections::BTreeMap;
use core::alloc::Layout;
use core::ffi::c_void;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MTOS_OK, MtStatus};
use base_kabi::{ByteSlice, DpcFn, HostApi, IsrFn, KDRV_ABI_VERSION, PciAddr};
use mtoskrnl_hal_core::{HalPlatform, PhysAddr, VirtAddr, cpu, platform};
use mtoskrnl_ke_ts as ts;
use mtoskrnl_ke_vm as vm;

use crate::{Driver, log, open, publish, reply, send};

/// A driver's HostApi.
pub struct Host(HostApi);

// SAFETY: the raw pointer in HostApi is host_ctx, the address of the
// Driver owning this Host; the rest are function pointers. Sharing them
// between threads is what drivers do.
unsafe impl Send for Host {}
// SAFETY: as Send; nothing in HostApi changes after construction.
unsafe impl Sync for Host {}

impl Host {
    pub fn new(id: u32, d: *const Driver) -> Host {
        Host(HostApi {
            abi_version: KDRV_ABI_VERSION,
            driver_id: id,
            host_ctx: d as *mut c_void,
            alloc: h_alloc,
            dealloc: h_dealloc,
            map_mmio: h_map_mmio,
            unmap_mmio: h_unmap_mmio,
            alloc_dma: h_alloc_dma,
            dealloc_dma: h_dealloc_dma,
            dma_sync: h_dma_sync,
            port_read_u8: h_port_read_u8,
            port_write_u8: h_port_write_u8,
            pci_find: h_pci_find,
            pci_read_cfg: h_pci_read_cfg,
            pci_write_cfg: h_pci_write_cfg,
            register_irq: h_register_irq,
            publish_endpoint: h_publish_endpoint,
            reply_msg: h_reply_msg,
            open_channel: h_open_channel,
            send_msg: h_send_msg,
            query_time: h_query_time,
            sleep_ms: h_sleep_ms,
            yield_thread: h_yield_thread,
            log: h_log,
            wake: h_wake,
            pci_bar: h_pci_bar,
        })
    }

    pub fn api(&self) -> *const HostApi {
        &self.0
    }
}

fn drv<'a>(ctx: *mut c_void) -> &'a Driver {
    // SAFETY: host_ctx is the Driver's own address (Host::new). Driver
    // code, the only caller, runs only while the Driver is alive: the
    // registry or an endpoint holds it, and a dead driver is never entered.
    unsafe { &*(ctx as *const Driver) }
}

fn status(r: Result<(), MtStatus>) -> u32 {
    r.err().unwrap_or(MTOS_OK)
}

// The bytes a driver passed; empty when ptr is null.
fn bytes<'a>(s: ByteSlice) -> &'a [u8] {
    if s.ptr.is_null() || s.len == 0 {
        return &[];
    }
    // SAFETY: a driver passes memory it owns for the call's duration (the
    // HostApi contract); Ring 0 drivers are trusted not to lie about it.
    unsafe { core::slice::from_raw_parts(s.ptr, s.len) }
}

fn text<'a>(s: ByteSlice) -> Result<&'a str, MtStatus> {
    core::str::from_utf8(bytes(s)).map_err(|_| MTOS_ERR_INVALID_ARG)
}

fn put<T>(out: *mut T, v: T) -> Result<(), MtStatus> {
    if out.is_null() {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    // SAFETY: a non-null out pointer is the driver's to write (contract).
    unsafe { out.write(v) };
    Ok(())
}

/// Frees what a dead driver left: pool blocks and MMIO mappings.
pub fn release(pool: BTreeMap<usize, (usize, usize)>, mmio: BTreeMap<usize, usize>) {
    for (p, (size, align)) in pool {
        if let Ok(l) = Layout::from_size_align(size, align) {
            // SAFETY: p came from alloc_zeroed with this layout and the
            // driver, now dead, never freed it.
            unsafe { free(p as *mut u8, l) };
        }
    }
    for (va, len) in mmio {
        // SAFETY: the mapping was made for the driver, which is dead.
        unsafe { vm::unmap_mmio(VirtAddr(va), len) };
    }
}

// All pool is non-paged in M1.
extern "C" fn h_alloc(ctx: *mut c_void, size: usize, align: usize, _non_paged: bool) -> *mut u8 {
    let Ok(l) = Layout::from_size_align(size, align) else {
        return core::ptr::null_mut();
    };
    if size == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: l has a non-zero size.
    let p = unsafe { alloc_zeroed(l) };
    if !p.is_null() {
        drv(ctx).res.lock().pool.insert(p as usize, (size, align));
    }
    p
}

extern "C" fn h_dealloc(ctx: *mut c_void, ptr: *mut u8, size: usize, align: usize) {
    let d = drv(ctx);
    let mut r = d.res.lock();
    if r.pool.get(&(ptr as usize)) != Some(&(size, align)) {
        drop(r);
        log(&d.name, "dealloc of a block it does not hold");
        return;
    }
    r.pool.remove(&(ptr as usize));
    drop(r);
    // SAFETY: the driver got ptr from h_alloc with this layout (checked
    // against the record above) and gives it back once.
    unsafe { free(ptr, Layout::from_size_align_unchecked(size, align)) };
}

extern "C" fn h_map_mmio(ctx: *mut c_void, phys: u64, len: usize, out_va: *mut *mut u8) -> u32 {
    // SAFETY: Ring 0 drivers are trusted with device memory; what they map
    // is recorded and unmapped when they go.
    let va = match unsafe { vm::map_mmio(PhysAddr(phys), len) } {
        Ok(v) => v,
        Err(e) => return e,
    };
    drv(ctx).res.lock().mmio.insert(va.0, len);
    status(put(out_va, va.0 as *mut u8))
}

extern "C" fn h_unmap_mmio(ctx: *mut c_void, va: *mut u8, len: usize) -> u32 {
    let d = drv(ctx);
    if d.res.lock().mmio.remove(&(va as usize)) != Some(len) {
        return MTOS_ERR_NOT_FOUND;
    }
    // SAFETY: the driver mapped [va, va+len) and gives it back.
    unsafe { vm::unmap_mmio(VirtAddr(va as usize), len) };
    MTOS_OK
}

extern "C" fn h_alloc_dma(ctx: *mut c_void, len: usize, align: usize, max_phys: u64, out_phys: *mut u64, out_va: *mut *mut u8) -> u32 {
    if out_phys.is_null() || out_va.is_null() {
        return MTOS_ERR_INVALID_ARG;
    }
    let (pa, va) = match vm::alloc_dma(len, align, max_phys) {
        Ok(x) => x,
        Err(e) => return e,
    };
    drv(ctx).res.lock().dma.insert(pa.0, (va.0, len));
    let _ = put(out_phys, pa.0);
    status(put(out_va, va.0 as *mut u8))
}

extern "C" fn h_dealloc_dma(ctx: *mut c_void, phys: u64, va: *mut u8, len: usize) -> u32 {
    let d = drv(ctx);
    let mut r = d.res.lock();
    if r.dma.get(&phys) != Some(&(va as usize, len)) {
        return MTOS_ERR_NOT_FOUND;
    }
    r.dma.remove(&phys);
    drop(r);
    vm::free_dma(PhysAddr(phys), len);
    MTOS_OK
}

extern "C" fn h_dma_sync(ctx: *mut c_void, va: *mut u8, len: usize, to_device: bool) -> u32 {
    let (a, b) = (va as usize, (va as usize).saturating_add(len));
    if !drv(ctx).res.lock().dma.values().any(|&(v, l)| a >= v && b <= v + l) {
        return MTOS_ERR_INVALID_ARG;
    }
    vm::dma_sync(VirtAddr(a), len, to_device);
    MTOS_OK
}

extern "C" fn h_port_read_u8(ctx: *mut c_void, port: u16, out_val: *mut u8) -> u32 {
    if !drv(ctx).ports.contains(&port) {
        return MTOS_ERR_ACCESS;
    }
    // SAFETY: port is on the allowlist the driver was loaded with.
    match unsafe { cpu().port_read_u8(port) } {
        Ok(v) => status(put(out_val, v)),
        Err(e) => e,
    }
}

extern "C" fn h_port_write_u8(ctx: *mut c_void, port: u16, val: u8) -> u32 {
    if !drv(ctx).ports.contains(&port) {
        return MTOS_ERR_ACCESS;
    }
    // SAFETY: as h_port_read_u8.
    status(unsafe { cpu().port_write_u8(port, val) })
}

// PCI config space through the HAL's platform. A Ring 0 driver is trusted
// with any function; only segment 0 exists.
fn pci() -> Result<&'static dyn HalPlatform, MtStatus> {
    platform().ok_or(MTOS_ERR_UNSUPPORTED)
}

fn pci_find(class: u32, mask: u32, index: u32) -> Result<PciAddr, MtStatus> {
    let c = pci()?;
    let mut n = 0;
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            for func in 0..8u8 {
                if c.pci_read_cfg(bus, dev, func, 0, 2)? == 0xFFFF {
                    if func == 0 {
                        break;
                    }
                    continue;
                }
                if (c.pci_read_cfg(bus, dev, func, 8, 4)? >> 8) & mask == class & mask {
                    if n == index {
                        return Ok(PciAddr { seg: 0, bus, dev, func });
                    }
                    n += 1;
                }
                // Header type bit 7: the device has functions past 0.
                if func == 0 && c.pci_read_cfg(bus, dev, 0, 0x0E, 1)? & 0x80 == 0 {
                    break;
                }
            }
        }
    }
    Err(MTOS_ERR_NOT_FOUND)
}

extern "C" fn h_pci_find(_: *mut c_void, class_code: u32, class_mask: u32, index: u32, out_addr: *mut PciAddr) -> u32 {
    status(pci_find(class_code, class_mask, index).and_then(|a| put(out_addr, a)))
}

fn cfg_offset(addr: &PciAddr, offset: u16) -> Result<u8, MtStatus> {
    if addr.seg != 0 {
        return Err(MTOS_ERR_NOT_FOUND);
    }
    u8::try_from(offset).map_err(|_| MTOS_ERR_INVALID_ARG)
}

extern "C" fn h_pci_read_cfg(_: *mut c_void, addr: PciAddr, offset: u16, width: u8, out_val: *mut u32) -> u32 {
    let r = cfg_offset(&addr, offset).and_then(|o| pci()?.pci_read_cfg(addr.bus, addr.dev, addr.func, o, width));
    status(r.and_then(|v| put(out_val, v)))
}

extern "C" fn h_pci_write_cfg(_: *mut c_void, addr: PciAddr, offset: u16, width: u8, val: u32) -> u32 {
    let (o, p) = match cfg_offset(&addr, offset).and_then(|o| Ok((o, pci()?))) {
        Ok(x) => x,
        Err(e) => return e,
    };
    // SAFETY: Ring 0 drivers are trusted with the devices they drive.
    status(unsafe { p.pci_write_cfg(addr.bus, addr.dev, addr.func, o, width, val) })
}

// Memory BAR n as the CPU sees it; MTOS_ERR_NOT_FOUND if unassigned or
// outside what the platform forwards.
fn pci_bar(addr: &PciAddr, n: u8) -> Result<u64, MtStatus> {
    if n > 5 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let p = pci()?;
    let o = cfg_offset(addr, 0x10 + 4 * n as u16)?;
    let lo = p.pci_read_cfg(addr.bus, addr.dev, addr.func, o, 4)?;
    if lo & 1 != 0 {
        return Err(MTOS_ERR_UNSUPPORTED);
    }
    let mut a = (lo & !0xF) as u64;
    if (lo >> 1) & 3 == 2 {
        if n == 5 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        a |= (p.pci_read_cfg(addr.bus, addr.dev, addr.func, o + 4, 4)? as u64) << 32;
    }
    if a == 0 {
        return Err(MTOS_ERR_NOT_FOUND);
    }
    p.pci_mem_phys(a).ok_or(MTOS_ERR_NOT_FOUND)
}

extern "C" fn h_pci_bar(_: *mut c_void, addr: PciAddr, bar: u8, out_phys: *mut u64) -> u32 {
    status(pci_bar(&addr, bar).and_then(|a| put(out_phys, a)))
}

extern "C" fn h_register_irq(ctx: *mut c_void, irq: u32, isr: IsrFn, dpc: DpcFn, drv_ctx: *mut c_void) -> u32 {
    status(crate::irq::register(drv(ctx), irq, isr, dpc, drv_ctx as usize))
}

extern "C" fn h_wake(ctx: *mut c_void) {
    let _ = crate::irq::wake(drv(ctx));
}

extern "C" fn h_publish_endpoint(ctx: *mut c_void, name: ByteSlice, out_chan: *mut u64) -> u32 {
    let r = text(name).and_then(|n| publish(drv(ctx), n)).and_then(|c| put(out_chan, c.0));
    status(r)
}

extern "C" fn h_reply_msg(ctx: *mut c_void, chan: u64, tag: u16, m: ByteSlice) -> u32 {
    status(reply(drv(ctx), chan, tag, bytes(m)))
}

extern "C" fn h_open_channel(ctx: *mut c_void, name: ByteSlice, out_chan: *mut u64) -> u32 {
    status(text(name).and_then(|n| open(drv(ctx), n)).and_then(|c| put(out_chan, c.0)))
}

extern "C" fn h_send_msg(ctx: *mut c_void, chan: u64, tag: u16, m: ByteSlice) -> u32 {
    status(send(drv(ctx), chan, tag, bytes(m)))
}

// No wall clock yet: unix time is 0.
extern "C" fn h_query_time(_: *mut c_void, out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> u32 {
    if !out_mono_ns.is_null() {
        let _ = put(out_mono_ns, ts::now());
    }
    if !out_unix_ns.is_null() {
        let _ = put(out_unix_ns, 0);
    }
    MTOS_OK
}

extern "C" fn h_sleep_ms(_: *mut c_void, ms: u32) {
    ts::sleep(ms as u64 * 1_000_000);
}

extern "C" fn h_yield_thread(_: *mut c_void) {
    ts::yield_now();
}

extern "C" fn h_log(ctx: *mut c_void, _level: u8, t: ByteSlice) {
    let d = drv(ctx);
    match text(t) {
        Ok(s) => log(&d.name, s),
        Err(_) => log(&d.name, "(log text not UTF-8)"),
    }
}
