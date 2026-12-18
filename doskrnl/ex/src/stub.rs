// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64 hand-off checks and Phase 0 bring-up of the memory and executive
//! cores, reported over the early console for test-qemu.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use base_abi::{
    DOS_BIND_REPLACE, DOS_CAP_ALL, DOS_ERR_ACCESS, DOS_ERR_NOT_FOUND, DOS_ERR_UNSUPPORTED, DOS_INVALID_FID,
    DOS_NS_SHARE, DOS_OK, DOS_OP_READ, DOS_WAIT_PRIVATE, DosCompletion, DosStatus, MT_KIND_DLL, MT_KIND_EXE,
};
use base_bootabi::{BOOT_ABI_VERSION, BootInfo, BootMemoryKind, BootMemoryRegion, HHDM_BASE, KERNEL_VIRT_BASE, MMIO_BASE};
use base_proto::{ClientId, QID_DIR, QID_FILE, Qid, ReqCtx, Server, Stat, WalkResult};
use doskrnl_hal_core::{EarlyConsole, HalCpuCore, Irql, PhysAddr, VirtAddr, set_cpu};
use doskrnl_hal_cpu_amd64::{self as hal, CPU, SyscallFrame, TrapFrame, paging};
use doskrnl_hal_plat_vm::{Console, Uart16550};
use doskrnl_ke_ts as ts;
use doskrnl_ke_vm as vm;
use doskrnl_msg::{self as msg, ChannelId, Endpoint, KERNEL, Served};
use doskrnl_ns::Namespace;
use doskrnl_ps::{self as ps, Startup};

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
        _ => {}
    }
    if from_user {
        ps::exit_if_killed();
    }
}

fn on_syscall(f: &mut SyscallFrame) {
    f.rax = ts::syscall(f.rax as u32, [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9]) as u64;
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

fn heap_ok() -> bool {
    let v: Vec<u64> = (0..1000).collect();
    let b = Box::new(7u32);
    let m: BTreeMap<u32, u32> = (0..100).map(|i| (i, 2 * i)).collect();
    v.iter().sum::<u64>() == 499_500 && *b == 7 && m[&50] == 100
}

fn dma_ok() -> bool {
    let Ok((pa, va)) = vm::alloc_dma(16 * 1024, 64 * 1024, 1 << 32) else {
        return false;
    };
    let ok = pa.0 % (64 * 1024) == 0 && pa.0 + 16 * 1024 <= 1 << 32 && va.0 as u64 == HHDM_BASE + pa.0;
    vm::free_dma(pa, 16 * 1024);
    ok
}

fn mmio_ok(ioapic: u32) -> bool {
    // SAFETY: the MADT puts an IOAPIC at this address; we only read its
    // version register.
    let Ok(va) = (unsafe { vm::map_mmio(PhysAddr(ioapic as u64), 0x20) }) else {
        return false;
    };
    // SAFETY: va maps the IOAPIC's IOREGSEL (+0) and IOWIN (+0x10).
    let v = unsafe {
        (va.0 as *mut u32).write_volatile(1);
        ((va.0 + 0x10) as *const u32).read_volatile()
    };
    // SAFETY: nothing else uses this mapping.
    unsafe { vm::unmap_mmio(va, 0x20) };
    v & 0xFF != 0 && v != u32::MAX
}

static STOP: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU32 = AtomicU32::new(0);
static DPC_ARG: AtomicUsize = AtomicUsize::new(0);
static TAG: AtomicU32 = AtomicU32::new(0);

fn finish() {
    DONE.fetch_add(1, Ordering::Release);
    let _ = ts::futex_wake(0, DONE.as_ptr() as usize, DOS_WAIT_PRIVATE, u32::MAX);
}

// Never yields: the stopper only runs if the timer preempts this.
fn spinner(_: usize) {
    while !STOP.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    finish();
}

fn stopper(_: usize) {
    ts::sleep(30_000_000);
    STOP.store(true, Ordering::Release);
    finish();
}

fn completer(tid: usize) {
    ts::sleep(10_000_000);
    let c = DosCompletion { tag: TAG.load(Ordering::Relaxed) as u16, op: 0, flags: 0, status: 0, user_data: 7, bytes: 0, reserved: 0 };
    let _ = ts::ring_complete(tid as ts::Tid, c);
}

fn sleep_ok() -> bool {
    let t0 = CPU.monotonic_ns();
    ts::sleep(20_000_000);
    CPU.monotonic_ns() - t0 >= 20_000_000
}

fn threads_ok() -> bool {
    if ts::spawn(spinner, 0).is_err() || ts::spawn(stopper, 0).is_err() {
        return false;
    }
    loop {
        let d = DONE.load(Ordering::Acquire);
        if d == 2 {
            return true;
        }
        let same = || DONE.load(Ordering::Acquire) == d;
        if ts::futex_wait(0, DONE.as_ptr() as usize, DOS_WAIT_PRIVATE, &same, 2_000_000_000).is_err() {
            return false;
        }
    }
}

fn dpc_ok() -> bool {
    if ts::queue_dpc(|a| DPC_ARG.store(a, Ordering::Release), 42).is_err() {
        return false;
    }
    ts::sleep(10_000_000);
    DPC_ARG.load(Ordering::Acquire) == 42
}

fn ring_ok() -> bool {
    let Ok(tag) = ts::ring_reserve() else {
        return false;
    };
    TAG.store(tag as u32, Ordering::Relaxed);
    if ts::spawn(completer, ts::current() as usize).is_err() {
        return false;
    }
    let mut out = [DosCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 4];
    matches!(ts::wait_many(&mut out, 2_000_000_000), Ok(1)) && out[0].tag == tag && out[0].user_data == 7
}

// A root directory holding one file.
struct OneFile {
    name: &'static str,
    data: &'static [u8],
    fids: BTreeMap<u32, bool>,
}

const HELLO: &[u8] = b"hello from ns";

impl OneFile {
    const fn new(name: &'static str, data: &'static [u8]) -> OneFile {
        OneFile { name, data, fids: BTreeMap::new() }
    }

    fn qid(file: bool) -> Qid {
        Qid { kind: if file { QID_FILE } else { QID_DIR }, version: 0, path: file as u64 }
    }

    fn is_file(&self, fid: u32) -> Result<bool, DosStatus> {
        self.fids.get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
    }
}

impl Server for OneFile {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, if v == base_proto::PROTO_VERSION { base_proto::PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.insert(fid, false);
        Ok(OneFile::qid(false))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
        let mut file = self.is_file(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if file || *n != self.name {
                break;
            }
            file = true;
            w.wqid[w.nwqid as usize] = OneFile::qid(true);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, file);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), DosStatus> {
        Ok((OneFile::qid(self.is_file(fid)?), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        if !self.is_file(fid)? {
            return Err(DOS_ERR_UNSUPPORTED);
        }
        let d = &self.data[(offset as usize).min(self.data.len())..];
        let n = d.len().min(out.len());
        out[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        let file = self.is_file(fid)?;
        out.qid = OneFile::qid(file);
        out.size = if file { self.data.len() as u64 } else { 0 };
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, _: u32) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

// Answers every request from a fresh kernel thread, after request() has
// returned: the caller must really block on the reply.
struct Later;

static LATER: Served<OneFile> = Served::new(OneFile::new("hello", HELLO));
static QUEUE: ts::Mutex<VecDeque<(ChannelId, ReqCtx, Vec<u8>)>> = ts::Mutex::new(16, VecDeque::new());

fn later_worker(_: usize) {
    let Some((chan, ctx, req)) = QUEUE.lock().pop_front() else {
        return;
    };
    if let Some(r) = LATER.request(chan, ctx, &req) {
        let _ = msg::reply(chan, r);
    }
}

impl Endpoint for Later {
    fn request(&self, chan: ChannelId, ctx: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        QUEUE.lock().push_back((chan, ctx, req.to_vec()));
        if ts::spawn(later_worker, 0).is_err() {
            QUEUE.lock().pop_back();
        }
        None
    }
}

fn read_hello(n: &mut Namespace, path: &str) -> Result<Vec<u8>, DosStatus> {
    let (f, _) = n.walk(path)?;
    n.open(f, 0)?;
    let r = n.read(f, 0, 64);
    n.clunk(f)?;
    r
}

fn ns_ok() -> bool {
    let mut n = Namespace::new(ClientId(1));
    let Ok(c) = msg::open_channel(Arc::new(Served::new(OneFile::new("hello", HELLO)))) else {
        return false;
    };
    n.mount(c, "\\test", DOS_BIND_REPLACE, b"").is_ok() && read_hello(&mut n, "\\TEST\\hello").as_deref() == Ok(HELLO)
}

fn async_ok(n: &mut Namespace, c: ChannelId) -> bool {
    n.mount(c, "\\late", DOS_BIND_REPLACE, b"").is_ok() && read_hello(n, "\\late\\hello").as_deref() == Ok(HELLO)
}

fn async_read_ok(n: &mut Namespace) -> bool {
    let Ok((f, _)) = n.walk("\\late\\hello") else {
        return false;
    };
    let (chan, sfid) = match n.open(f, 0).and_then(|_| n.io.fids.get(f)) {
        Ok(x) => (x.chan, x.sfid),
        Err(_) => return false,
    };
    let Ok(tag) = ts::ring_reserve() else {
        return false;
    };
    if msg::read_async(chan, n.client, sfid, 6, 64, tag, 99, 0x1000).is_err() {
        ts::ring_cancel(tag);
        return false;
    }
    let mut out = [DosCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 1];
    let ok = matches!(ts::wait_many(&mut out, 2_000_000_000), Ok(1))
        && (out[0].tag, out[0].op, out[0].status, out[0].user_data) == (tag, DOS_OP_READ, DOS_OK, 99)
        && msg::take_bounce(ts::current(), tag).is_some_and(|b| b.data == HELLO[6..] && b.dest == 0x1000);
    let _ = n.clunk(f);
    ok
}

// The stand-in dos.dll's code, entered as LdrInitializeThunk with rdi =
// DosStartupInfo and rsi = the exe's base. It exits with 42 if every step
// works, else with the number of the step that failed. The last part
// leaves a thread blocked forever in DosWaitAddress for DosExitProcess
// to kill.
global_asm!(
    ".pushsection .rodata.mtdos_usertest, \"a\"",
    ".global mtdos_usertest_start",
    "mtdos_usertest_start:",
    "mov r12, rdi",
    "mov r13, rsi",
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
    // 3: DosCreateSection(4096, R|W, DOS_INVALID_FID, &sec).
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
    // 4: DosMapView(sec, 0, 4096, R|W, NULL, &va), then use it.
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
    // 6: DosCreateThread(exit 7) and DosWaitThread on it.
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
    ".global mtdos_usertest_end",
    "mtdos_usertest_end:",
    ".popsection",
);

unsafe extern "C" {
    static mtdos_usertest_start: u8;
    static mtdos_usertest_end: u8;
}

fn user_code() -> &'static [u8] {
    // SAFETY: the two symbols bracket the test code assembled above.
    unsafe {
        let s = &raw const mtdos_usertest_start;
        let e = &raw const mtdos_usertest_end;
        core::slice::from_raw_parts(s, e.offset_from(s) as usize)
    }
}

/// A minimal MT-DOS image: one R|X PT_LOAD over the whole file, a note of
/// kind, and code at 0x100 (also the entry).
fn test_elf(kind: u32, code: &[u8]) -> Vec<u8> {
    const CODE: usize = 0x100;
    let mut b = vec![0u8; CODE + code.len()];
    let len = b.len() as u64;
    let mut put = |off: usize, v: &[u8]| b[off..off + v.len()].copy_from_slice(v);
    put(0, &[0x7f, b'E', b'L', b'F', 2, 1, 1]);
    put(16, &3u16.to_le_bytes());
    put(18, &62u16.to_le_bytes());
    put(20, &1u32.to_le_bytes());
    put(24, &(CODE as u64).to_le_bytes());
    put(32, &64u64.to_le_bytes());
    put(52, &64u16.to_le_bytes());
    put(54, &56u16.to_le_bytes());
    put(56, &2u16.to_le_bytes());
    // PT_LOAD R|X
    for (off, v) in [(64, 1u64 | 5 << 32), (72, 0), (80, 0), (88, 0), (96, len), (104, len), (112, 4096)] {
        put(off, &v.to_le_bytes());
    }
    // PT_NOTE R at 176
    for (off, v) in [(120, 4u64 | 4 << 32), (128, 176), (136, 176), (144, 176), (152, 28), (160, 28), (168, 4)] {
        put(off, &v.to_le_bytes());
    }
    put(176, &7u32.to_le_bytes());
    put(180, &8u32.to_le_bytes());
    put(184, &kind.to_le_bytes());
    put(188, b"MT-DOS\0\0");
    put(196, &1u32.to_le_bytes());
    put(CODE, code);
    b
}

fn user_process() -> Result<i32, DosStatus> {
    ps::load_dosdll(&test_elf(MT_KIND_DLL, user_code()))?;
    let exe: &'static [u8] = Vec::leak(test_elf(MT_KIND_EXE, &[0x0f, 0x0b]));
    let chan = msg::open_channel(Arc::new(Served::new(OneFile::new("test.exe", exe))))?;
    let mut ns = Namespace::new(KERNEL);
    ns.mount(chan, "\\t", DOS_BIND_REPLACE, b"")?;
    let (fid, _) = ns.walk("\\t\\test.exe")?;
    ns.open(fid, base_proto::OREAD)?;
    let k = ps::kernel_process(ns)?;
    let s = Startup { flags: 0, argv: vec![b"test".to_vec()], cwd: String::new(), std: [DOS_INVALID_FID; 3] };
    let (_, child) = ps::create_process(&k, fid, &s, DOS_NS_SHARE, DOS_CAP_ALL)?;
    ps::wait_process(&child, 5_000_000_000)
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
    let ioapic = match unsafe { doskrnl_hal_fw_acpi::find_madt_hhdm(info.acpi_rsdp_phys, info.hhdm_offset) } {
        Ok(m) => {
            let r = m.isa_irq_route(1).unwrap();
            let _ = writeln!(o, "acpi: {} ioapic, isa irq1 -> gsi {}", m.nioapic, r.gsi);
            (m.nioapic > 0).then_some(m.ioapics[0].addr)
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

    // Phase 0: memory core, then executive core (doskrnl-design.md §8).
    // SAFETY: once, on the boot CPU; CR3 is the running root and only the
    // trampoline lives in the lower half.
    if let Err(e) = unsafe { vm::init(map, PhysAddr(hal::read_cr3() & !0xFFF)) } {
        let _ = writeln!(o, "vm: error {e}");
        return;
    }
    let _ = writeln!(o, "vm: {} MiB free", vm::free_pages() / 256);
    if heap_ok() {
        let _ = writeln!(o, "vm: heap ok");
    }
    if dma_ok() {
        let _ = writeln!(o, "vm: dma ok");
    }
    if ioapic.is_some_and(mmio_ok) {
        let _ = writeln!(o, "vm: mmio ok");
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

    if sleep_ok() {
        let _ = writeln!(o, "ts: sleep ok");
    }
    if threads_ok() {
        let _ = writeln!(o, "ts: preempt futex ok");
    }
    if dpc_ok() {
        let _ = writeln!(o, "ts: dpc ok");
    }
    if ring_ok() {
        let _ = writeln!(o, "ts: ring ok");
    }
    if ns_ok() {
        let _ = writeln!(o, "ns: walk read ok");
    }
    let mut n = Namespace::new(ClientId(2));
    if let Ok(c) = msg::open_channel(Arc::new(Later)) {
        if async_ok(&mut n, c) {
            let _ = writeln!(o, "msg: async reply ok");
        }
        if async_read_ok(&mut n) {
            let _ = writeln!(o, "msg: async read ok");
        }
    }
    match user_process() {
        Ok(42) => {
            let _ = writeln!(o, "ps: user process ok");
        }
        r => {
            let _ = writeln!(o, "ps: user process {r:?}");
        }
    }
    let _ = writeln!(o, "doskrnl halted");
    ts::exit()
}
