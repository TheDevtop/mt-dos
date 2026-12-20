// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64 boot (mtoskrnl-design.md §8): Phase 0 brings up the memory and
//! executive cores; Phase 1 starts the built-in servers, loads the boot
//! drivers from boot.bnd, mounts C:\ and spawns C:\MTOS\Programs\sm.exe.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::{MTOS_BIND_BEFORE, MTOS_BIND_CREATE, MTOS_BIND_REPLACE, MTOS_CAP_ALL, MTOS_ERR_BUSY, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MTOS_NS_COPY, MtStatus};
use base_bootabi::{
    BOOT_ABI_VERSION, BootBundleKind, BootInfo, BootMemoryKind, BootMemoryRegion, Bundle, HHDM_BASE,
    MTDB_FLAG_BOOT_CRITICAL,
};
use base_proto::{ClientId, OREAD, ORDWR};
use mtoskrnl_hal_core::{EarlyConsole, HalCpuCore, Irql, PhysAddr, VirtAddr, set_cpu};
use mtoskrnl_hal_cpu_amd64::{self as hal, CPU, SyscallFrame, TrapFrame};
use mtoskrnl_hal_plat_vm::{Console, Uart16550};
use mtoskrnl_ke_ts as ts;
use mtoskrnl_ke_vm as vm;
use mtoskrnl_msg::{self as msg, ChannelId, KERNEL};
use mtoskrnl_drv::IRQ_SLOTS;
use mtoskrnl_ns::{MtFid, Namespace};
use mtoskrnl_ps::{self as ps, Startup};

use crate::{check, syscall};

struct Out<'a>(&'a dyn EarlyConsole);

impl Write for Out<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

static UART_PORT: AtomicU64 = AtomicU64::new(0);
static CPU_REF: &dyn HalCpuCore = &CPU;
static SYSCALLS: &dyn ts::SyscallHandler = &crate::syscall::Handler;

fn uart() -> Uart16550 {
    Uart16550::new(&CPU, UART_PORT.load(Ordering::Relaxed) as u16)
}

pub fn panic(p: &core::panic::PanicInfo) {
    // SAFETY: never lowered: the kernel stops here, and High keeps the
    // timer from running other threads meanwhile.
    unsafe { CPU.raise_irql(Irql::High) };
    let u = uart();
    let _ = match p.location() {
        Some(l) => writeln!(Out(&u), "panic: {} at {}:{}", p.message(), l.file(), l.line()),
        None => writeln!(Out(&u), "panic: {}", p.message()),
    };
}

fn on_trap(f: &mut TrapFrame) {
    let cr2 = hal::read_cr2();
    // A fault in Ring 3 ends the process, not the kernel.
    if f.cs & 3 != 0 && ps::current().is_some() {
        ps::exit_process(-1);
    }
    if f.cs & 3 == 0 {
        if f.vector == 14 {
            vm::page_fault(VirtAddr(cr2 as usize));
        }
        // An overflow faults again pushing the #PF frame, so it arrives
        // as a double fault with CR2 in the guard.
        if f.vector == 8 && vm::in_stack_guard(VirtAddr(cr2 as usize)) {
            panic!("kernel stack overflow at {cr2:#x}");
        }
    }
    let _ = writeln!(Out(&uart()), "trap {} err {:#x} rip {:#x} cr2 {:#x}", f.vector, f.error, f.rip, cr2);
    crate::halt()
}

fn on_irq(v: u8, from_user: bool) {
    match v {
        hal::VEC_TIMER => ts::clock(),
        hal::VEC_DISPATCH => ts::dispatch(),
        v if v >= hal::VEC_DEVICE && v - hal::VEC_DEVICE < IRQ_SLOTS as u8 => mtoskrnl_drv::interrupt((v - hal::VEC_DEVICE) as usize),
        _ => {}
    }
    if from_user {
        ps::exit_if_killed();
    }
}

fn on_syscall(f: &mut SyscallFrame) {
    f.rax = ts::syscall(f.rax as u32, [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9]) as u64;
}

// Phase 1's built-in servers (mtoskrnl-design.md §8), mounted in the
// kernel's namespace.
fn servers() -> Result<Namespace, MtStatus> {
    let srv = msg::open_channel(mtoskrnl_sv_srv::endpoint())?;
    let pipe = msg::open_channel(mtoskrnl_sv_pipe::endpoint())?;
    syscall::SRV.store(srv.0, Ordering::Release);
    syscall::PIPE.store(pipe.0, Ordering::Release);
    let mut ns = Namespace::new(KERNEL);
    ns.mount(srv, "\\srv", MTOS_BIND_REPLACE, b"")?;
    ns.mount(pipe, "\\pipe", MTOS_BIND_REPLACE, b"")?;
    let others = [
        ("\\proc", mtoskrnl_sv_proc::endpoint()),
        ("\\env", mtoskrnl_sv_env::endpoint()),
        ("\\vol", mtoskrnl_sv_vol::endpoint()),
        ("\\dev", mtoskrnl_sv_dev::endpoint()),
        ("\\net", mtoskrnl_sv_net::endpoint()),
        ("\\dev\\kdrv", mtoskrnl_drv::kdrv_endpoint()),
    ];
    for (path, ep) in others {
        ns.mount(msg::open_channel(ep)?, path, MTOS_BIND_REPLACE, b"")?;
    }
    Ok(ns)
}

// \env\ follows processes: a child gets a copy of its parent's.
struct Hooks;

impl ps::ProcessHook for Hooks {
    fn spawned(&self, parent: ClientId, child: ClientId) {
        mtoskrnl_sv_env::fork(parent, child);
    }
    fn exited(&self, client: ClientId) {
        mtoskrnl_sv_env::free(client);
    }
}

static HOOKS: Hooks = Hooks;

// Drivers publish their endpoints in \srv\.
struct Publisher;

impl mtoskrnl_drv::EndpointPublisher for Publisher {
    fn publish(&self, name: &str, chan: ChannelId) -> Result<(), MtStatus> {
        mtoskrnl_sv_srv::publish(name, chan)?;
        if name == "kbd0" {
            KBD.store(chan.0, Ordering::Release);
            ts::spawn(kbd_feeder, 0)?;
        }
        Ok(())
    }
    fn lookup(&self, name: &str) -> Option<ChannelId> {
        mtoskrnl_sv_srv::lookup(name)
    }
    fn delist(&self, name: &str) {
        mtoskrnl_sv_srv::delist(name)
    }
}

static PUBLISHER: Publisher = Publisher;

// Where each ISA IRQ arrives, from the MADT: gsi, then bit 32 active low,
// bit 33 level, bit 34 known.
static ISA: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

// Driver IRQs through the IOAPIC, slot s on vector VEC_DEVICE + s.
struct Router;

impl mtoskrnl_drv::IrqRouter for Router {
    fn route(&self, irq: u32, slot: usize) -> Result<(), MtStatus> {
        let r = ISA.get(irq as usize).map_or(0, |a| a.load(Ordering::Relaxed));
        if r & 1 << 34 == 0 || slot >= IRQ_SLOTS {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        hal::ioapic_route(r as u32, hal::VEC_DEVICE + slot as u8, r & 1 << 32 != 0, r & 1 << 33 != 0)
    }
    fn unroute(&self, irq: u32) {
        if let Some(a) = ISA.get(irq as usize) {
            hal::ioapic_mask(a.load(Ordering::Relaxed) as u32);
        }
    }
}

static ROUTER: Router = Router;

static KBD: AtomicU64 = AtomicU64::new(0);

// \srv\kbd0 into \dev\cons, until the keyboard goes. Its driver publishes
// from inside its entry, so the first attach may find it still loading.
fn kbd_feeder(_: usize) {
    let c = ChannelId(KBD.load(Ordering::Acquire));
    let root = loop {
        match msg::attach(c, KERNEL, b"") {
            Ok((f, _)) => break f,
            Err(MTOS_ERR_BUSY) => ts::sleep(10_000_000),
            Err(_) => return,
        }
    };
    let data = msg::walk(c, KERNEL, root, &["data"]).ok().and_then(|w| w.0);
    let _ = msg::clunk(c, KERNEL, root);
    let Some(data) = data else {
        return;
    };
    if msg::open(c, KERNEL, data, OREAD).is_ok() {
        while let Ok(b) = msg::read(c, KERNEL, data, 0, 64) {
            mtoskrnl_sv_dev::input(&b);
        }
    }
    let _ = msg::clunk(c, KERNEL, data);
}

fn drv_log(name: &str, text: &str) {
    let _ = writeln!(Out(&uart()), "{name}: {text}");
}

// Every tick: COM1, which has no interrupt routed, for \dev\cons, and
// the TCP/IP stack's timers.
fn poller(_: usize) {
    let u = uart();
    loop {
        let mut b = [0u8; 64];
        let mut n = 0;
        while n < b.len() {
            let Some(c) = u.try_read_byte() else {
                break;
            };
            b[n] = c;
            n += 1;
        }
        if n > 0 {
            mtoskrnl_sv_dev::input(&b[..n]);
        }
        mtoskrnl_sv_net::tick();
        ts::sleep(10_000_000);
    }
}

/// boot.bnd, where the bootloader left it in RAM.
///
/// # Safety
/// Only until Phase 1 reclaims it.
pub unsafe fn bundle(info: &BootInfo) -> &'static [u8] {
    // SAFETY: the bundle is RAM, which the HHDM maps; the caller keeps
    // to the time it is not yet reclaimed.
    unsafe { core::slice::from_raw_parts((HHDM_BASE + info.boot_bundle_phys) as *const u8, info.boot_bundle_len as usize) }
}

// The bundle has no room for a driver's cfg string.
const CFG: [(&str, &[u8]); 2] = [("sys-virtio-blk.sys", b"transport=auto"), ("sys-fat.sys", b"blk=blk0;part=auto")];
const FAT: &str = "fat0";
const SM: &str = "C:\\MTOS\\Programs\\sm.exe";
const MTDLL: &str = "C:\\MTOS\\Library\\mtos.dll";

fn fail(what: &str) -> impl FnOnce(MtStatus) -> String + '_ {
    move |e| format!("{what}: error {e}")
}

fn open(ns: &mut Namespace, path: &str, mode: u8) -> Result<MtFid, String> {
    let (f, _) = ns.walk(path).map_err(fail(path))?;
    ns.open(f, mode).map_err(fail(path))?;
    Ok(f)
}

// Phase 1 after the servers: the boot drivers, C:\, mtos.dll, \lib\ and
// sm.exe, whose exit code it returns. An error names the step.
fn phase1(mut ns: Namespace, info: &BootInfo, map: &[BootMemoryRegion]) -> Result<i32, String> {
    // SAFETY: reclaimed below, once the drivers are loaded: they copy
    // their images.
    let b = Bundle::parse(unsafe { bundle(info) }).map_err(|e| format!("boot.bnd: {e:?}"))?;
    for e in (0..b.len()).filter_map(|i| b.get(i)) {
        if e.kind != BootBundleKind::SysDriver as u32 || e.flags & MTDB_FLAG_BOOT_CRITICAL == 0 {
            continue;
        }
        let cfg = CFG.iter().find(|c| c.0 == e.name).map_or(&b""[..], |c| c.1);
        mtoskrnl_drv::load(e.data, cfg, &[]).map_err(fail(e.name))?;
    }
    let fat = mtoskrnl_sv_srv::lookup(FAT).ok_or_else(|| fail("\\srv\\fat0")(MTOS_ERR_NOT_FOUND))?;
    ns.mount(fat, "C:\\", MTOS_BIND_REPLACE, b"").map_err(fail("C:\\"))?;
    let dll = open(&mut ns, MTDLL, OREAD)?;
    let r = ps::read_all(&ns, dll).and_then(|d| ps::load_mtdll(&d));
    let _ = ns.clunk(dll);
    r.map_err(fail(MTDLL))?;
    ns.bind("C:\\MTOS\\Library", "\\lib", MTOS_BIND_REPLACE).map_err(fail("\\lib"))?;
    // The override is optional: a disk without it still boots.
    let _ = ns.bind("C:\\ProgramData\\Library", "\\lib", MTOS_BIND_BEFORE | MTOS_BIND_CREATE);
    // SAFETY: b and its entries are not used past here.
    unsafe { vm::reclaim(map, BootMemoryKind::BootBundle) };

    let cons = open(&mut ns, "\\dev\\cons", ORDWR)?;
    let exe = open(&mut ns, SM, OREAD)?;
    let k = ps::kernel_process(ns).map_err(fail("kernel process"))?;
    let s = Startup { flags: 0, argv: vec![SM.as_bytes().to_vec()], cwd: String::from("C:\\"), std: [cons; 3] };
    let (_, sm) = ps::create_process(&k, exe, &s, MTOS_NS_COPY, MTOS_CAP_ALL).map_err(fail(SM))?;
    ps::wait_process(&sm, u64::MAX).map_err(fail(SM))
}

pub fn run(info: &'static BootInfo) {
    UART_PORT.store(info.early_uart_phys, Ordering::Relaxed);
    set_cpu(&CPU_REF);
    // SAFETY: info came from the bootloader.
    let Some(con) = (unsafe { Console::from_boot(info, &CPU) }) else {
        return;
    };
    let mut o = Out(con.get());
    if info.abi_version != BOOT_ABI_VERSION || info.struct_size as usize != size_of::<BootInfo>() || info.hhdm_offset != HHDM_BASE {
        let _ = writeln!(o, "mtoskrnl: bad BootInfo");
        return;
    }
    let _ = writeln!(o, "mtoskrnl ok");

    hal::set_trap_handler(on_trap);
    // SAFETY: first thing on the boot CPU, interrupts off, boot stack live.
    unsafe { hal::init() };
    let _ = writeln!(o, "hal: gdt idt ok");

    // SAFETY: the bootloader maps all firmware RAM, which holds the ACPI
    // tables, in the HHDM.
    let ioapic = match unsafe { mtoskrnl_hal_fw_acpi::find_madt_hhdm(info.acpi_rsdp_phys, info.hhdm_offset) } {
        Ok(m) => {
            for (i, a) in ISA.iter().enumerate() {
                if let Some(r) = m.isa_irq_route(i as u8) {
                    a.store(r.gsi as u64 | (r.active_low as u64) << 32 | (r.level as u64) << 33 | 1 << 34, Ordering::Relaxed);
                }
            }
            let r = m.isa_irq_route(1).unwrap();
            let _ = writeln!(o, "acpi: {} ioapic, isa irq1 -> gsi {}", m.nioapic, r.gsi);
            (m.nioapic > 0).then_some(m.ioapics[0])
        }
        Err(e) => {
            let _ = writeln!(o, "acpi: error {e}");
            None
        }
    };

    // SAFETY: mem_map_ptr is an HHDM pointer to mem_map_len regions.
    let map = unsafe { core::slice::from_raw_parts(info.mem_map_ptr as *const BootMemoryRegion, info.mem_map_len as usize) };
    let usable: u64 = map.iter().filter(|r| r.kind == BootMemoryKind::Usable as u32).map(|r| r.page_count).sum();
    let _ = writeln!(o, "mem: {} regions, {} MiB usable", map.len(), usable / 256);

    // Phase 0: memory core, then executive core.
    // SAFETY: once, on the boot CPU; CR3 is the running root and only the
    // trampoline lives in the lower half.
    if let Err(e) = unsafe { vm::init(map, PhysAddr(hal::read_cr3() & !0xFFF)) } {
        let _ = writeln!(o, "vm: error {e}");
        return;
    }
    // From here on the console lives as long as the kernel: \dev\cons
    // writes to it.
    let con: &'static Console = Box::leak(Box::new(con));
    let mut o = Out(con.get());
    let _ = writeln!(o, "vm: {} MiB free", vm::free_pages() / 256);
    if let Some(io) = ioapic {
        // SAFETY: the MADT puts an IOAPIC there; the HAL keeps the mapping.
        match unsafe { vm::map_mmio(PhysAddr(io.addr as u64), 0x20) } {
            // SAFETY: va maps its registers, for good; interrupts are off.
            Ok(va) => unsafe { hal::ioapic_init(va.0, io.gsi_base) },
            Err(e) => {
                let _ = writeln!(o, "vm: ioapic error {e}");
            }
        }
    }

    if let Err(e) = ts::init() {
        let _ = writeln!(o, "ts: error {e}");
        return;
    }
    hal::set_irq_handler(on_irq);
    hal::set_syscall_handler(on_syscall);
    ts::set_syscall_handler(&SYSCALLS);
    // SAFETY: once, after hal::init, interrupts still off.
    let tsc = match unsafe { hal::init_timer() } {
        Ok(hz) => hz,
        Err(e) => {
            let _ = writeln!(o, "hal: timer error {e}");
            return;
        }
    };
    // SAFETY: the IDT, IRQ handler, LAPIC and scheduler are all up.
    unsafe { hal::enable_interrupts() };
    let _ = writeln!(o, "ts: timer {} Hz, tsc {} MHz", hal::HZ, tsc / 1_000_000);

    // Phase 1.
    mtoskrnl_sv_dev::set_console(con.get());
    ps::set_process_hook(&HOOKS);
    if let Err(e) = mtoskrnl_drv::init(&PUBLISHER, &ROUTER, drv_log) {
        let _ = writeln!(o, "drv: error {e}");
        return;
    }
    let boot = match servers() {
        Ok(ns) => ns,
        Err(e) => {
            let _ = writeln!(o, "sv: error {e}");
            return;
        }
    };
    if ts::spawn(poller, 0).is_err() {
        let _ = writeln!(o, "sv: no poller");
    }
    check::run(&mut o, &boot, info, ioapic.map(|io| io.addr));
    let _ = match phase1(boot, info, map) {
        Ok(code) => writeln!(o, "boot: {SM} exited {code}"),
        Err(e) => writeln!(o, "boot: {e}"),
    };
    ts::exit()
}
