// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64 hand-off checks, reported over the early console for test-qemu.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::DOS_ERR_ACCESS;
use base_bootabi::{BOOT_ABI_VERSION, BootInfo, BootMemoryKind, BootMemoryRegion, KERNEL_VIRT_BASE, MMIO_BASE};
use doskrnl_hal_core::{EarlyConsole, PhysAddr, VirtAddr};
use doskrnl_hal_cpu_amd64::{self as hal, CPU, TrapFrame, paging};
use doskrnl_hal_plat_vm::{Console, Uart16550};

struct Out<'a>(&'a dyn EarlyConsole);

impl Write for Out<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

static UART_PORT: AtomicU64 = AtomicU64::new(0);

fn on_trap(f: &mut TrapFrame) {
    let u = Uart16550::new(&CPU, UART_PORT.load(Ordering::Relaxed) as u16);
    let _ = writeln!(Out(&u), "trap {} err {:#x} rip {:#x} cr2 {:#x}", f.vector, f.error, f.rip, hal::read_cr2());
    crate::halt()
}

#[repr(C, align(4096))]
struct Page([u8; 4096]);

static mut TEST_PAGE: Page = Page([0; 4096]);
static mut TABLES: [Page; 3] = [Page([0; 4096]), Page([0; 4096]), Page([0; 4096])];

fn kphys(info: &BootInfo, va: usize) -> PhysAddr {
    PhysAddr(info.kernel_phys_base + (va as u64 - KERNEL_VIRT_BASE))
}

fn paging_ok(info: &BootInfo) -> bool {
    let root = PhysAddr(hal::read_cr3());
    let page = (&raw mut TEST_PAGE) as usize;
    // SAFETY: CR3 is the bootloader's hierarchy; its tables are RAM in the HHDM.
    let pa = unsafe { paging::translate(root, VirtAddr(page), info.hhdm_offset) };
    if pa != Some(kphys(info, page)) {
        return false;
    }
    let mut next = 0;
    let mut alloc = || {
        // SAFETY: TABLES is zeroed bss used only here, and handed out once each.
        let t = unsafe { (&raw mut TABLES).cast::<Page>().add(next) } as usize;
        next += 1;
        (next <= 3).then(|| kphys(info, t))
    };
    let alias = MMIO_BASE as usize + (1 << 44);
    let flags = paging::PTE_W | paging::PTE_NX;
    // SAFETY: alias lies in the unused upper MMIO window; it maps a kernel
    // page we own, so the alias cannot break anything.
    if unsafe { paging::map_4k(root, VirtAddr(alias), pa.unwrap(), flags, info.hhdm_offset, &mut alloc) }.is_err() {
        return false;
    }
    // SAFETY: alias now maps TEST_PAGE; both views are only touched here.
    unsafe {
        (alias as *mut u64).write_volatile(0x4D54_444F_5321);
        (page as *const u64).read_volatile() == 0x4D54_444F_5321
    }
}

pub fn run(info: &'static BootInfo) {
    UART_PORT.store(info.early_uart_phys, Ordering::Relaxed);
    // SAFETY: info came from the bootloader.
    let Some(con) = (unsafe { Console::from_boot(info, &CPU) }) else {
        return;
    };
    let mut o = Out(con.get());
    if info.abi_version != BOOT_ABI_VERSION || info.struct_size as usize != size_of::<BootInfo>() {
        let _ = writeln!(o, "doskrnl: bad BootInfo");
        return;
    }
    let _ = writeln!(o, "doskrnl ok");

    hal::set_trap_handler(on_trap);
    // SAFETY: first thing on the boot CPU, interrupts off, boot stack live.
    unsafe { hal::init() };
    let _ = writeln!(o, "hal: gdt idt ok");

    let mut buf = [0u8; 8];
    let low = hal::copy_from_user(&mut buf, VirtAddr(0x1000));
    let high = hal::copy_from_user(&mut buf, VirtAddr(KERNEL_VIRT_BASE as usize));
    if low == Err(DOS_ERR_ACCESS) && high == Err(DOS_ERR_ACCESS) {
        let _ = writeln!(o, "hal: user copy fixup ok");
    }

    if paging_ok(info) {
        let _ = writeln!(o, "hal: paging ok");
    }

    // SAFETY: the bootloader maps all firmware RAM, which holds the ACPI
    // tables, in the HHDM.
    match unsafe { doskrnl_hal_fw_acpi::find_madt_hhdm(info.acpi_rsdp_phys, info.hhdm_offset) } {
        Ok(m) => {
            let r = m.isa_irq_route(1).unwrap();
            let _ = writeln!(o, "acpi: {} ioapic, isa irq1 -> gsi {}", m.nioapic, r.gsi);
        }
        Err(e) => {
            let _ = writeln!(o, "acpi: error {e}");
        }
    }

    // SAFETY: mem_map_ptr is an HHDM pointer to mem_map_len regions.
    let map = unsafe { core::slice::from_raw_parts(info.mem_map_ptr as *const BootMemoryRegion, info.mem_map_len as usize) };
    let usable: u64 = map.iter().filter(|r| r.kind == BootMemoryKind::Usable as u32).map(|r| r.page_count).sum();
    let _ = writeln!(o, "mem: {} regions, {} MiB usable", map.len(), usable / 256);
    let _ = writeln!(o, "doskrnl halted");
}
