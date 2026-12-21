// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Boot (mtoskrnl-design.md §8): Phase 0 brings up the memory and
//! executive cores; Phase 1 starts the built-in servers, loads the boot
//! drivers from boot.bnd, mounts C:\ and spawns C:\MTOS\Programs\sm.exe.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use core::fmt::{self, Write};
use core::sync::atomic::Ordering;

use base_abi::{MTOS_BIND_BEFORE, MTOS_BIND_CREATE, MTOS_BIND_REPLACE, MTOS_CAP_ALL, MTOS_ERR_BUSY, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MTOS_NS_COPY, MtStatus};
use base_bootabi::{
    BOOT_ABI_VERSION, BootBundleKind, BootInfo, BootMemoryKind, BootMemoryRegion, Bundle, HHDM_BASE,
    MTDB_FLAG_BOOT_CRITICAL,
};
use base_proto::{ClientId, OREAD, ORDWR};
use mtoskrnl_hal as hal;
use mtoskrnl_hal_core::{EarlyConsole, HalHandlers, Irq, Irql, Trap, TrapKind, VirtAddr, cpu, set_handlers};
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

static SYSCALLS: &dyn ts::SyscallHandler = &crate::syscall::Handler;

pub fn panic(p: &core::panic::PanicInfo) {
    // SAFETY: never lowered: the kernel stops here, and High keeps the
    // timer from running other threads meanwhile.
    unsafe { cpu().raise_irql(Irql::High) };
    let Some(c) = hal::console() else {
        return;
    };
    let _ = match p.location() {
        Some(l) => writeln!(Out(c), "panic: {} at {}:{}", p.message(), l.file(), l.line()),
        None => writeln!(Out(c), "panic: {}", p.message()),
    };
}

// What the HAL calls on traps, interrupts and system calls.
struct Kernel;

impl HalHandlers for Kernel {
    fn trap(&self, t: &Trap) {
        // A fault in user mode ends the process, not the kernel.
        if t.from_user && ps::current().is_some() {
            ps::exit_process(-1);
        }
        if !t.from_user {
            if t.kind == TrapKind::PageFault {
                vm::page_fault(VirtAddr(t.addr));
            }
            // An amd64 overflow faults again pushing the #PF frame, so it
            // arrives as a double fault with the address in the guard.
            if t.kind == TrapKind::DoubleFault && vm::in_stack_guard(VirtAddr(t.addr)) {
                panic!("kernel stack overflow at {:#x}", t.addr);
            }
        }
        if let Some(c) = hal::console() {
            let _ = writeln!(Out(c), "trap {:?} code {:#x} info {:#x} pc {:#x} addr {:#x}", t.kind, t.code, t.info, t.pc, t.addr);
        }
        crate::halt()
    }

    fn irq(&self, irq: Irq, from_user: bool) {
        match irq {
            Irq::Timer => ts::clock(),
            Irq::Dispatch => ts::dispatch(),
            Irq::Device(s) if s < IRQ_SLOTS => mtoskrnl_drv::interrupt(s),
            Irq::Device(_) => {}
        }
        if from_user {
            ps::exit_if_killed();
        }
    }

    fn syscall(&self, nr: u32, a: [usize; 6]) -> usize {
        ts::syscall(nr, a.map(|r| r as u64)) as usize
    }
}

static KERNEL_REF: &dyn HalHandlers = &Kernel;

// Phase 1's built-in servers (mtoskrnl-design.md §8), mounted in the
// kernel's namespace.
fn servers() -> Result<Namespace, MtStatus> {
    let srv = msg::open_channel(mtoskrnl_sv_srv::endpoint())?;
    let pipe = msg::open_channel(mtoskrnl_sv_pipe::endpoint())?;
    syscall::SRV.store(srv.0, Ordering::Release);
    mtoskrnl_ns::set_srv(srv);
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
        ("\\dev\\dt", mtoskrnl_sv_dt::endpoint()),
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
        published(name, chan)
    }
    fn lookup(&self, name: &str) -> Option<ChannelId> {
        mtoskrnl_sv_srv::lookup(name)
    }
    fn delist(&self, name: &str) {
        mtoskrnl_sv_srv::delist(name)
    }
}

static PUBLISHER: Publisher = Publisher;

// Driver IRQs through the HAL's interrupt controller.
struct Router;

impl mtoskrnl_drv::IrqRouter for Router {
    fn route(&self, irq: u32, slot: usize) -> Result<(), MtStatus> {
        if slot >= IRQ_SLOTS {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        hal::route_irq(irq, slot)
    }
    fn unroute(&self, irq: u32) {
        hal::unroute_irq(irq)
    }
}

static ROUTER: Router = Router;

/// What a driver publishes or a Ring 3 server posts in \srv\ that the
/// kernel uses itself: a keyboard, kbd<n>, is fed into \dev\cons; a NIC,
/// ether<n>, is attached to \net\.
pub fn published(name: &str, chan: ChannelId) -> Result<(), MtStatus> {
    let num = |prefix| name.strip_prefix(prefix).filter(|n| !n.is_empty()).and_then(|n| n.parse::<u16>().ok());
    if num("kbd").is_some() {
        ts::spawn(kbd_feeder, chan.0 as usize)?;
    }
    if let Some(n) = num("ether") {
        ts::spawn(ether_pump, (chan.0 as usize) << 16 | n as usize)?;
    }
    Ok(())
}

// The fid of name in the server on c. A driver publishes from inside its
// entry, so the first attach may find it still loading.
fn srv_file(c: ChannelId, name: &str) -> Option<u32> {
    let root = loop {
        match msg::attach(c, KERNEL, b"") {
            Ok((f, _)) => break f,
            Err(MTOS_ERR_BUSY) => ts::sleep(10_000_000),
            Err(_) => return None,
        }
    };
    let f = msg::walk(c, KERNEL, root, &[name]).ok().and_then(|w| w.0);
    let _ = msg::clunk(c, KERNEL, root);
    f
}

// A keyboard's data into \dev\cons, until the keyboard goes.
fn kbd_feeder(chan: usize) {
    let c = ChannelId(chan as u64);
    let Some(data) = srv_file(c, "data") else {
        return;
    };
    if msg::open(c, KERNEL, data, OREAD).is_ok() {
        while let Ok(b) = msg::read(c, KERNEL, data, 0, 64) {
            mtoskrnl_sv_dev::input(&b);
        }
    }
    let _ = msg::clunk(c, KERNEL, data);
}

// A NIC's frames between its data and \net\, until a read fails. A read
// gives a frame or, after a few ms, MTOS_ERR_TIMEOUT, so the frames the
// stack has for the NIC go out in between.
fn ether_pump(arg: usize) {
    let (c, name) = (ChannelId((arg >> 16) as u64), format!("ether{}", arg & 0xFFFF));
    let (Some(data), Some(addr)) = (srv_file(c, "data"), srv_file(c, "addr")) else {
        return;
    };
    let mac = msg::open(c, KERNEL, addr, OREAD).and_then(|_| msg::read(c, KERNEL, addr, 0, 64)).ok().and_then(|b| mac(&b));
    let _ = msg::clunk(c, KERNEL, addr);
    let net = match mac {
        Some(m) if msg::open(c, KERNEL, data, ORDWR).is_ok() => mtoskrnl_sv_net::attach(&name, m).ok(),
        _ => None,
    };
    if let Some(net) = net {
        loop {
            match msg::read(c, KERNEL, data, 0, mtoskrnl_sv_net::ETHER_MTU as u32) {
                Ok(f) if !f.is_empty() => mtoskrnl_sv_net::input(net, &f),
                Ok(_) | Err(MTOS_ERR_TIMEOUT) => {}
                Err(_) => break,
            }
            // A frame the NIC could not send is lost, as on the wire.
            while let Some(f) = mtoskrnl_sv_net::output(net) {
                let _ = msg::write(c, KERNEL, data, 0, &f);
            }
        }
    }
    let _ = msg::clunk(c, KERNEL, data);
}

// `dca632aabbcc`.
fn mac(b: &[u8]) -> Option<[u8; 6]> {
    let s = core::str::from_utf8(b).ok()?.trim();
    if s.len() != 12 {
        return None;
    }
    let mut m = [0u8; 6];
    for (i, x) in m.iter_mut().enumerate() {
        *x = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(m)
}

fn drv_log(name: &str, text: &str) {
    if let Some(c) = hal::console() {
        let _ = writeln!(Out(c), "{name}: {text}");
    }
}

// Every tick: the console UART, which has no interrupt routed, for
// \dev\cons, and the TCP/IP stack's timers.
fn poller(_: usize) {
    let Some(u) = hal::console() else {
        return;
    };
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
fn phase1(o: &mut impl Write, mut ns: Namespace, info: &BootInfo, map: &[BootMemoryRegion]) -> Result<i32, String> {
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
    let _ = writeln!(o, "boot: C:\\ mounted");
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
    // SAFETY: first thing; info came from the bootloader.
    let Some(con) = (unsafe { hal::early(info) }) else {
        return;
    };
    let mut o = Out(con);
    if info.abi_version != BOOT_ABI_VERSION || info.struct_size as usize != size_of::<BootInfo>() || info.hhdm_offset != HHDM_BASE {
        let _ = writeln!(o, "mtoskrnl: bad BootInfo");
        return;
    }
    let _ = writeln!(o, "mtoskrnl ok");

    set_handlers(&KERNEL_REF);
    // SAFETY: first thing on the boot CPU after early, interrupts off,
    // boot stack live.
    if let Err(e) = unsafe { hal::init(info, &mut o) } {
        let _ = writeln!(o, "hal: error {e}");
        return;
    }

    // SAFETY: mem_map_ptr is an HHDM pointer to mem_map_len regions.
    let map = unsafe { core::slice::from_raw_parts(info.mem_map_ptr as *const BootMemoryRegion, info.mem_map_len as usize) };
    let usable: u64 = map.iter().filter(|r| r.kind == BootMemoryKind::Usable as u32).map(|r| r.page_count).sum();
    let _ = writeln!(o, "mem: {} regions, {} MiB usable", map.len(), usable / 256);

    // Phase 0: memory core, then executive core.
    // SAFETY: once, on the boot CPU; the boot root is running and only the
    // trampoline lives in the lower half.
    if let Err(e) = unsafe { vm::init(map, hal::boot_root()) } {
        let _ = writeln!(o, "vm: error {e}");
        return;
    }
    let _ = writeln!(o, "vm: {} MiB free", vm::free_pages() / 256);
    let mut mmio = |pa, len| {
        // SAFETY: the HAL maps only the interrupt controller the firmware
        // names, and keeps the mapping.
        unsafe { vm::map_mmio(pa, len) }
    };
    // SAFETY: once, after the memory core, interrupts off.
    if let Err(e) = unsafe { hal::init_interrupts(&mut mmio) } {
        let _ = writeln!(o, "hal: interrupt controller error {e}");
    }

    if let Err(e) = ts::init() {
        let _ = writeln!(o, "ts: error {e}");
        return;
    }
    ts::set_syscall_handler(&SYSCALLS);
    // SAFETY: once, after the interrupt controller, interrupts still off.
    let hz = match unsafe { hal::init_timer() } {
        Ok(hz) => hz,
        Err(e) => {
            let _ = writeln!(o, "hal: timer error {e}");
            return;
        }
    };
    // SAFETY: the trap handlers, interrupt controller and scheduler are up.
    unsafe { hal::enable_interrupts() };
    let _ = writeln!(o, "ts: timer {} Hz, clock {} MHz", hal::HZ, hz / 1_000_000);
    let mut dma = |len, max| vm::alloc_dma(len, 64, max);
    // SAFETY: once, after the timer; the HAL maps only devices the
    // firmware names, and keeps them and its DMA memory for good.
    if let Err(e) = unsafe { hal::init_platform(&mut mmio, &mut dma, &mut o) } {
        let _ = writeln!(o, "hal: platform error {e}");
    }

    // Phase 1.
    mtoskrnl_sv_dev::set_console(con);
    let dt = hal::dt_devices();
    mtoskrnl_sv_dt::set(&dt);
    let _ = writeln!(o, "dt: {} devices", dt.len());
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
    check::run(&mut o, &boot, info);
    let _ = match phase1(&mut o, boot, info, map) {
        Ok(code) => writeln!(o, "boot: {SM} exited {code}"),
        Err(e) => writeln!(o, "boot: {e}"),
    };
    ts::exit()
}
