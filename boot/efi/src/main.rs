// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

mod fs;
mod handoff;
mod loader;
mod memmap;
mod uefi;

#[cfg(target_arch = "aarch64")]
#[path = "arch/aarch64.rs"]
mod arch;
#[cfg(target_arch = "x86_64")]
#[path = "arch/amd64.rs"]
mod arch;

use core::fmt::Write;
use core::mem::size_of;
use core::ptr;

use base_bootabi::{
    BOOT_ABI_VERSION, BOOT_STACK_SIZE, BOOT_STACK_TOP, BootFramebuffer, BootInfo, BootMemoryKind, BootMemoryRegion,
    BootPixelFormat, Bundle, EarlyUartKind, FirmwareKind, HHDM_BASE, KERNEL_VIRT_BASE,
};
use boot_vid::{Console, ERR_BG, ERR_FG};

use handoff::{Attr, Layout, Tables};
use memmap::{Known, Map};
use uefi::*;

pub const PAGE: u64 = 4096;

/// What went wrong and the status or value that shows it.
pub type Fail = (&'static str, u64);

/// LoaderData pages, identity-mapped while the loader runs and never freed.
#[derive(Clone, Copy)]
pub struct Pages {
    pub phys: u64,
    pub len: u64,
}

impl Pages {
    pub fn slice(&self) -> &'static [u8] {
        // SAFETY: the pages were allocated by Mem::alloc, cover len bytes,
        // are identity-mapped until the kernel takes over and never freed.
        unsafe { core::slice::from_raw_parts(self.phys as *const u8, self.len as usize) }
    }

    pub fn slice_mut(&mut self) -> &'static mut [u8] {
        // SAFETY: as slice; &mut self keeps this the only live view.
        unsafe { core::slice::from_raw_parts_mut(self.phys as *mut u8, self.len as usize) }
    }
}

pub struct Mem<'a> {
    pub bs: &'a BootServices,
}

impl Mem<'_> {
    /// Zeroed LoaderData pages covering len bytes.
    pub fn alloc(&self, len: u64) -> Result<Pages, Fail> {
        let n = len.div_ceil(PAGE).max(1);
        let mut phys = 0u64;
        let st = (self.bs.allocate_pages)(ALLOCATE_ANY_PAGES, LOADER_DATA, n as usize, &mut phys);
        if st != SUCCESS {
            return Err(("out of memory", st as u64));
        }
        // SAFETY: the firmware just handed us n identity-mapped pages.
        unsafe { ptr::write_bytes(phys as *mut u8, 0, (n * PAGE) as usize) };
        Ok(Pages { phys, len: n * PAGE })
    }
}

struct Log {
    serial: Option<arch::Serial>,
    vid: Option<Console>,
}

impl Write for Log {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if let Some(u) = &self.serial {
            for b in s.bytes() {
                if b == b'\n' {
                    u.write_byte(b'\r');
                }
                u.write_byte(b);
            }
        }
        if let Some(v) = &mut self.vid {
            v.write_str(s);
        }
        Ok(())
    }
}

fn fail(log: &mut Log, step: &str, (why, status): Fail) -> ! {
    if let Some(v) = &mut log.vid {
        v.set_colors(ERR_FG, ERR_BG);
    }
    let _ = writeln!(log, "[BOOT-ERR] {step}: {why} (status={status:#x})");
    arch::halt()
}

fn config_table(st: &SystemTable, guid: &Guid) -> u64 {
    if st.configuration_table.is_null() {
        return 0;
    }
    // SAFETY: the firmware's configuration table has
    // number_of_table_entries entries.
    let t = unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries) };
    t.iter().find(|c| c.guid == *guid).map_or(0, |c| c.table as u64)
}

fn dtb(phys: u64) -> Option<&'static [u8]> {
    if phys == 0 {
        return None;
    }
    // SAFETY: the firmware published a DTB at phys; its header says how long
    // it is, and it stays in place (we never free firmware memory).
    unsafe {
        let total = u32::from_be(((phys + 4) as *const u32).read_unaligned()) as usize;
        Some(core::slice::from_raw_parts(phys as *const u8, total))
    }
}

fn gop(bs: &BootServices) -> Option<BootFramebuffer> {
    let mut p: *mut core::ffi::c_void = ptr::null_mut();
    if (bs.locate_protocol)(&GOP_GUID, ptr::null_mut(), &mut p) != SUCCESS || p.is_null() {
        return None;
    }
    // SAFETY: locate_protocol returned the GOP interface; its mode and info
    // pointers are owned by the firmware and valid while boot services run.
    let (mode, info) = unsafe {
        let mode = (*(p as *const Gop)).mode.as_ref()?;
        (mode, mode.info.as_ref()?)
    };
    let (fmt, m) = match info.pixel_format {
        0 => (BootPixelFormat::Rgbx8888, [0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000]),
        1 => (BootPixelFormat::Bgrx8888, [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000]),
        2 => (BootPixelFormat::Bitmask, info.masks),
        _ => return None,
    };
    Some(BootFramebuffer {
        phys_base: mode.frame_buffer_base,
        size: mode.frame_buffer_size as u64,
        width: info.width,
        height: info.height,
        stride_pixels: info.pixels_per_scan_line,
        pixel_format: fmt as u32,
        red_mask: m[0],
        green_mask: m[1],
        blue_mask: m[2],
        reserved_mask: m[3],
    })
}

#[unsafe(no_mangle)]
pub extern "efiapi" fn efi_main(image: Handle, st: *mut SystemTable) -> Status {
    if image.is_null() || st.is_null() {
        return INVALID_PARAMETER;
    }
    // SAFETY: the firmware passes a valid system table to the image entry.
    let st = unsafe { &*st };
    if st.hdr.signature != SYSTEM_TABLE_SIGNATURE || st.boot_services.is_null() {
        return INVALID_PARAMETER;
    }
    // SAFETY: checked non-null; boot services live until ExitBootServices.
    let bs = unsafe { &*st.boot_services };
    (bs.set_watchdog_timer)(0, 0, 0, ptr::null());
    let mem = Mem { bs };

    let mut rsdp = config_table(st, &ACPI20_GUID);
    if rsdp == 0 {
        rsdp = config_table(st, &ACPI10_GUID);
    }
    let dtb_phys = config_table(st, &DTB_GUID);
    let mut log = Log { serial: arch::Serial::init(dtb(dtb_phys)), vid: None };
    let fb = gop(bs);
    if let Some(f) = &fb {
        // SAFETY: GOP reported this framebuffer; it is identity-mapped and
        // only the loader draws to it until the kernel starts.
        log.vid = unsafe { Console::new(f.phys_base as *mut u8, f) }.ok();
    }
    let _ = writeln!(log, "MTOS loader");

    let kfile = fs::read(&mem, image, "\\MTOS\\mtoskrnl.exe").unwrap_or_else(|e| fail(&mut log, "read mtoskrnl.exe", e));
    let kernel = loader::load(&mem, kfile.slice()).unwrap_or_else(|e| fail(&mut log, "load mtoskrnl.exe", e));
    let bnd = fs::read(&mem, image, "\\MTOS\\boot.bnd").unwrap_or_else(|e| fail(&mut log, "read boot.bnd", e));
    let nbnd = match Bundle::parse(bnd.slice()) {
        Ok(b) => b.len(),
        Err(e) => fail(&mut log, "check boot.bnd", ("invalid MTDB bundle", e as u64)),
    };
    if cfg!(target_arch = "x86_64") && rsdp == 0 {
        fail(&mut log, "firmware tables", ("no ACPI RSDP", 0));
    }
    if cfg!(target_arch = "aarch64") && dtb_phys == 0 {
        fail(&mut log, "firmware tables", ("no device tree", 0));
    }
    // The kernel reads the device tree after it frees boot memory, where
    // the firmware may have put it: it gets a copy marked firmware data.
    let dt = dtb(dtb_phys).map(|b| {
        let mut p = mem.alloc(b.len() as u64).unwrap_or_else(|e| fail(&mut log, "copy device tree", e));
        p.slice_mut()[..b.len()].copy_from_slice(b);
        p
    });
    let dtb_phys = dt.as_ref().map_or(0, |p| p.phys);
    arch::check().unwrap_or_else(|e| fail(&mut log, "check cpu", e));
    let _ = writeln!(log, "kernel {:#x} bytes, entry {:#x}; boot.bnd {} entries", kernel.image.len, kernel.entry, nbnd);

    let step = "prepare hand-off";
    let stack = mem.alloc(BOOT_STACK_SIZE).unwrap_or_else(|e| fail(&mut log, step, e));
    let mut map = Map::new(&mem).unwrap_or_else(|e| fail(&mut log, step, e));
    let cap = map.len() + 64;
    let info_len = size_of::<BootInfo>() as u64 + (cap * size_of::<BootMemoryRegion>()) as u64;
    let info = mem.alloc(info_len).unwrap_or_else(|e| fail(&mut log, step, e));
    let pool_pages = 64 + 4 * map.len() as u64 + (map.ram_bytes() >> 29);
    let pool = mem.alloc(pool_pages * PAGE).unwrap_or_else(|e| fail(&mut log, step, e));

    let _ = writeln!(log, "MTOS boot ok");
    map.exit(&mem, image).unwrap_or_else(|e| fail(&mut log, "exit boot services", e));

    // Boot services are gone: no more UEFI calls from here on.
    let step = "build kernel address space";
    let mut known = [
        Known { start: kernel.image.phys, end: kernel.image.phys + kernel.image.len, kind: BootMemoryKind::KernelImage },
        Known { start: stack.phys, end: stack.phys + stack.len, kind: BootMemoryKind::KernelImage },
        Known { start: bnd.phys, end: bnd.phys + bnd.len.next_multiple_of(PAGE), kind: BootMemoryKind::BootBundle },
        Known { start: pool.phys, end: pool.phys + pool.len, kind: BootMemoryKind::PageTables },
        Known { start: info.phys, end: info.phys + info.len, kind: BootMemoryKind::FirmwareData },
        dt.as_ref().map_or(Known { start: 0, end: 0, kind: BootMemoryKind::FirmwareData }, |p| Known {
            start: p.phys,
            end: p.phys + p.len,
            kind: BootMemoryKind::FirmwareData,
        }),
    ];
    known.sort_unstable_by_key(|k| k.start);
    let rphys = info.phys + size_of::<BootInfo>() as u64;
    // SAFETY: info has room for BootInfo followed by cap regions, 8-aligned
    // (BootInfo is 176 bytes), and nothing else refers to it.
    let regions = unsafe { core::slice::from_raw_parts_mut(rphys as *mut BootMemoryRegion, cap) };
    let n = memmap::normalize(&map, &known, regions).unwrap_or_else(|e| fail(&mut log, step, e));
    let regions = &regions[..n];

    let (uart_kind, uart_phys) = log.serial.as_ref().map_or((EarlyUartKind::None, 0), |s| s.uart());
    let mut mmio = [(0u64, 0u64, Attr::Device); 2];
    let mut nmmio = 0;
    if let Some(f) = &fb {
        mmio[nmmio] = (f.phys_base, f.size, Attr::Framebuffer);
        nmmio += 1;
    }
    if uart_kind == EarlyUartKind::Pl011 || uart_kind == EarlyUartKind::MiniUart {
        mmio[nmmio] = (uart_phys, PAGE, Attr::Device);
        nmmio += 1;
    }
    let mut tables = Tables::new(pool);
    let layout = Layout { kernel: &kernel, stack: &stack, regions, mmio: &mmio[..nmmio] };
    let (lo, hi) = handoff::build(&mut tables, &layout).unwrap_or_else(|e| fail(&mut log, step, e));

    let bi = BootInfo {
        abi_version: BOOT_ABI_VERSION,
        struct_size: size_of::<BootInfo>() as u32,
        arch: arch::ARCH as u32,
        firmware_kind: match (rsdp != 0, dtb_phys != 0) {
            (true, true) => FirmwareKind::Both,
            (false, true) => FirmwareKind::DeviceTree,
            _ => FirmwareKind::Acpi,
        } as u32,
        flags: 0,
        reserved0: 0,
        mem_map_ptr: HHDM_BASE + rphys,
        mem_map_len: n as u64,
        kernel_phys_base: kernel.image.phys,
        kernel_virt_base: KERNEL_VIRT_BASE,
        kernel_size: kernel.image.len,
        hhdm_offset: HHDM_BASE,
        acpi_rsdp_phys: rsdp,
        dtb_phys,
        boot_bundle_phys: bnd.phys,
        boot_bundle_len: bnd.len,
        framebuffer: fb.unwrap_or(BootFramebuffer {
            phys_base: 0,
            size: 0,
            width: 0,
            height: 0,
            stride_pixels: 0,
            pixel_format: BootPixelFormat::None as u32,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
            reserved_mask: 0,
        }),
        early_uart_phys: uart_phys,
        early_uart_kind: uart_kind as u32,
        early_uart_baud: if uart_kind == EarlyUartKind::IoPort16550 { 115_200 } else { 0 },
        runtime_services_phys: st.runtime_services as u64,
    };
    // SAFETY: info starts with room for one BootInfo and is page-aligned.
    unsafe { (info.phys as *mut BootInfo).write(bi) };

    #[cfg(target_arch = "aarch64")]
    for p in [kernel.image, stack, bnd, info, pool] {
        arch::clean_range(p.phys, p.len);
    }
    // SAFETY: lo/hi map the kernel, its stack, BootInfo (through the HHDM)
    // and the trampoline page; boot services have exited.
    unsafe { arch::enter(lo, hi, BOOT_STACK_TOP, HHDM_BASE + info.phys, KERNEL_VIRT_BASE + kernel.entry) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    arch::halt()
}
