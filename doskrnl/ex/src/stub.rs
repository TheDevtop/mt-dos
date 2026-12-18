// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! amd64 hand-off checks and Phase 0 bring-up of the memory and executive
//! cores, reported over the early console for test-qemu.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use base_abi::{
    DOS_BIND_REPLACE, DOS_CAP_ALL, DOS_ERR_ACCESS, DOS_ERR_BAD_FORMAT, DOS_ERR_BROKEN_PIPE, DOS_ERR_BUSY,
    DOS_ERR_NOT_FOUND, DOS_ERR_UNLOADING, DOS_ERR_UNSUPPORTED,
    DOS_INVALID_FID, DOS_NS_SHARE, DOS_OK, DOS_OP_READ, DOS_WAIT_PRIVATE, DosCompletion, DosStatus, MT_KIND_DLL,
    MT_KIND_EXE,
};
use base_bootabi::{BOOT_ABI_VERSION, BootInfo, BootMemoryKind, BootMemoryRegion, Bundle, HHDM_BASE, KERNEL_VIRT_BASE, MMIO_BASE};
use base_proto::{ClientId, OREAD, ORDWR, QID_DIR, QID_FILE, Qid, ReqCtx, Server, Stat, WalkResult};
use doskrnl_hal_core::{EarlyConsole, HalCpuCore, Irql, PhysAddr, VirtAddr, set_cpu};
use doskrnl_hal_cpu_amd64::{self as hal, CPU, SyscallFrame, TrapFrame, paging};
use doskrnl_hal_plat_vm::{Console, Uart16550};
use doskrnl_ke_ts as ts;
use doskrnl_ke_vm as vm;
use doskrnl_msg::{self as msg, ChannelId, Endpoint, KERNEL, Served};
use doskrnl_ns::{DosFid, Namespace};
use doskrnl_ps::{self as ps, Process, Startup};

use crate::syscall;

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
    // argc 2: spin in DosQueryTime(NULL, NULL) until killed.
    "cmp dword ptr [r12 + 20], 2",
    "je 40f",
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
    "40:",
    "xor edi, edi",
    "xor esi, esi",
    "mov eax, 37",
    "syscall",
    "jmp 40b",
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

// Runs the test exe with argv under a kernel process owning ns.
fn spawn_test(mut ns: Namespace, argv: &[&str]) -> Result<Arc<Process>, DosStatus> {
    let exe: &'static [u8] = Vec::leak(test_elf(MT_KIND_EXE, &[0x0f, 0x0b]));
    let chan = msg::open_channel(Arc::new(Served::new(OneFile::new("test.exe", exe))))?;
    ns.mount(chan, "\\t", DOS_BIND_REPLACE, b"")?;
    let (fid, _) = ns.walk("\\t\\test.exe")?;
    ns.open(fid, OREAD)?;
    let k = ps::kernel_process(ns)?;
    let argv = argv.iter().map(|a| a.as_bytes().to_vec()).collect();
    let s = Startup { flags: 0, argv, cwd: String::new(), std: [DOS_INVALID_FID; 3] };
    let (_, child) = ps::create_process(&k, fid, &s, DOS_NS_SHARE, DOS_CAP_ALL)?;
    Ok(child)
}

fn user_process() -> Result<i32, DosStatus> {
    ps::load_dosdll(&test_elf(MT_KIND_DLL, user_code()))?;
    let child = spawn_test(Namespace::new(KERNEL), &["test"])?;
    ps::wait_process(&child, 5_000_000_000)
}

// Phase 1's built-in servers (doskrnl-design.md §8), mounted in the
// kernel's namespace.
fn servers() -> Result<Namespace, DosStatus> {
    let srv = msg::open_channel(doskrnl_sv_srv::endpoint())?;
    let pipe = msg::open_channel(doskrnl_sv_pipe::endpoint())?;
    syscall::SRV.store(srv.0, Ordering::Release);
    syscall::PIPE.store(pipe.0, Ordering::Release);
    let mut ns = Namespace::new(KERNEL);
    ns.mount(srv, "\\srv", DOS_BIND_REPLACE, b"")?;
    ns.mount(pipe, "\\pipe", DOS_BIND_REPLACE, b"")?;
    let others = [
        ("\\proc", doskrnl_sv_proc::endpoint()),
        ("\\env", doskrnl_sv_env::endpoint()),
        ("\\vol", doskrnl_sv_vol::endpoint()),
        ("\\dev", doskrnl_sv_dev::endpoint()),
        ("\\net", doskrnl_sv_net::endpoint()),
        ("\\dev\\kdrv", doskrnl_drv::kdrv_endpoint()),
    ];
    for (path, ep) in others {
        ns.mount(msg::open_channel(ep)?, path, DOS_BIND_REPLACE, b"")?;
    }
    Ok(ns)
}

// \env\ follows processes: a child gets a copy of its parent's.
struct Hooks;

impl ps::ProcessHook for Hooks {
    fn spawned(&self, parent: ClientId, child: ClientId) {
        doskrnl_sv_env::fork(parent, child);
    }
    fn exited(&self, client: ClientId) {
        doskrnl_sv_env::free(client);
    }
}

static HOOKS: Hooks = Hooks;

// Drivers publish their endpoints in \srv\.
struct Publisher;

impl doskrnl_drv::EndpointPublisher for Publisher {
    fn publish(&self, name: &str, chan: ChannelId) -> Result<(), DosStatus> {
        doskrnl_sv_srv::publish(name, chan)
    }
    fn lookup(&self, name: &str) -> Option<ChannelId> {
        doskrnl_sv_srv::lookup(name)
    }
    fn delist(&self, name: &str) {
        doskrnl_sv_srv::delist(name)
    }
}

static PUBLISHER: Publisher = Publisher;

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
            doskrnl_sv_dev::input(&b[..n]);
        }
        doskrnl_sv_net::tick();
        ts::sleep(10_000_000);
    }
}

fn read_file(n: &mut Namespace, path: &str) -> Result<Vec<u8>, DosStatus> {
    let (f, _) = n.walk(path)?;
    let r = n.open(f, OREAD).and_then(|_| n.read(f, 0, 512));
    n.clunk(f)?;
    r
}

// Starts an async read of fid that must not complete yet, runs poke, and
// returns what the read then got.
fn read_later(n: &Namespace, fid: DosFid, poke: impl FnOnce()) -> Result<Vec<u8>, DosStatus> {
    let f = n.io.fids.get(fid)?;
    let tag = ts::ring_reserve()?;
    if let Err(e) = msg::read_async(f.chan, n.client, f.sfid, 0, 64, tag, 5, 0) {
        ts::ring_cancel(tag);
        return Err(e);
    }
    let mut out = [DosCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 1];
    if ts::wait_many(&mut out, 0) != Err(base_abi::DOS_ERR_TIMEOUT) {
        return Err(DOS_ERR_ACCESS);
    }
    poke();
    if ts::wait_many(&mut out, 2_000_000_000)? != 1 || out[0].status != DOS_OK {
        return Err(out[0].status);
    }
    Ok(msg::take_bounce(ts::current(), tag).map(|b| b.data).unwrap_or_default())
}

fn dev_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let mut n = boot.child(ClientId(5), DOS_NS_SHARE)?;
    let zero = read_file(&mut n, "\\dev\\zero")? == [0; 512];
    let null = read_file(&mut n, "\\dev\\null")?.is_empty();
    let (c, _) = n.walk("\\dev\\cons")?;
    n.open(c, ORDWR)?;
    let line = read_later(&n, c, || doskrnl_sv_dev::input(b"typed\r"))?;
    Ok(zero && null && line == b"typed\n")
}

fn pipe_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let mut n = boot.child(ClientId(6), DOS_NS_SHARE)?;
    let (a, b) = syscall::pipe(&mut n)?;
    n.write(a, 0, b"ping")?;
    let ping = n.read(b, 0, 64)? == b"ping";
    let pong = read_later(&n, a, || {
        let _ = n.write(b, 0, b"pong");
    })? == b"pong";
    n.clunk(a)?;
    let eof = n.read(b, 0, 64)?.is_empty() && n.write(b, 0, b"x") == Err(DOS_ERR_BROKEN_PIPE);
    n.clunk(b)?;
    Ok(ping && pong && eof)
}

static WORKER: ts::Mutex<Option<(Namespace, DosFid)>> = ts::Mutex::new(16, None);

// A Ring 3 server in miniature: serves OneFile over its end of a posted
// pipe until the pipe goes.
fn post_worker(_: usize) {
    let Some((n, fid)) = WORKER.lock().take() else {
        return;
    };
    let mut srv = OneFile::new("hello", HELLO);
    let mut buf: Vec<u8> = Vec::new();
    while let Ok(d) = n.read(fid, 0, 4096) {
        if d.is_empty() {
            return;
        }
        buf.extend_from_slice(&d);
        while buf.len() >= 4 {
            let size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if buf.len() < size {
                break;
            }
            let req: Vec<u8> = buf.drain(..size).collect();
            let r = msg::serve(&mut srv, ReqCtx { client: KERNEL, tag: 0 }, &req);
            if n.write(fid, 0, &r).is_err() {
                return;
            }
        }
    }
}

fn post_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let mut n = boot.child(ClientId(7), DOS_NS_SHARE)?;
    let (a, b) = syscall::pipe(&mut n)?;
    let mut w = boot.child(ClientId(8), DOS_NS_SHARE)?;
    let wa = w.adopt(&n, a)?;
    n.clunk(a)?;
    *WORKER.lock() = Some((w, wa));
    ts::spawn(post_worker, 0)?;
    syscall::post_srv(&n, "hello", b)?;
    n.clunk(b)?;
    let (s, _) = n.walk("\\srv\\hello")?;
    let r = syscall::mount(&mut n, s, "\\posted", DOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    Ok(read_hello(&mut n, "\\posted\\hello")? == HELLO)
}

fn env_vol_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let mut n = boot.child(ClientId(9), DOS_NS_SHARE)?;
    let (d, _) = n.walk("\\env")?;
    let (f, _, _) = n.create(d, "path", ORDWR, QID_FILE)?;
    n.write(f, 0, b"C:\\bin")?;
    doskrnl_sv_env::fork(ClientId(9), ClientId(10));
    let mut m = boot.child(ClientId(10), DOS_NS_SHARE)?;
    let env = read_file(&mut m, "\\env\\path")? == b"C:\\bin";
    let c = msg::open_channel(Arc::new(Served::new(OneFile::new("README.TXT", HELLO))))?;
    m.mount(c, "C:\\", DOS_BIND_REPLACE, b"")?;
    let v = read_file(&mut m, "\\vol\\")?;
    Ok(env && Stat::decode(&v)?.0.name() == "C")
}

// Opens path read-write and returns it with what reading it gives.
fn open_rw(n: &mut Namespace, path: &str) -> Result<(DosFid, String), DosStatus> {
    let (f, _) = n.walk(path)?;
    n.open(f, ORDWR)?;
    let s = String::from_utf8(n.read(f, 0, 64)?).map_err(|_| DOS_ERR_ACCESS)?;
    Ok((f, s))
}

// A TCP connection over loopback, set up and used the Plan 9 way.
fn net_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let mut n = boot.child(ClientId(13), DOS_NS_SHARE)?;
    let (a, an) = open_rw(&mut n, "\\net\\tcp\\clone")?;
    n.write(a, 0, b"announce *!7")?;
    let (c, cn) = open_rw(&mut n, "\\net\\tcp\\clone")?;
    n.write(c, 0, b"connect 127.0.0.1!7")?;
    let (l, sn) = open_rw(&mut n, &format!("\\net\\tcp\\{an}\\listen"))?;
    let (cd, _) = n.walk(&format!("\\net\\tcp\\{cn}\\data"))?;
    n.open(cd, ORDWR)?;
    let (sd, _) = n.walk(&format!("\\net\\tcp\\{sn}\\data"))?;
    n.open(sd, ORDWR)?;
    n.write(cd, 0, b"over tcp")?;
    let got = n.read(sd, 0, 64)?;
    for f in [a, c, l, cd, sd] {
        n.clunk(f)?;
    }
    Ok(got == b"over tcp")
}

// sys-test.sys from the boot bundle: loaded, read through \srv\test,
// refused unload while mounted, forced out, gone.
fn drv_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, DosStatus> {
    // SAFETY: the bootloader put the bundle in RAM, which the HHDM maps;
    // nothing reclaims it yet.
    let b = unsafe { core::slice::from_raw_parts((HHDM_BASE + info.boot_bundle_phys) as *const u8, info.boot_bundle_len as usize) };
    let e = Bundle::parse(b).map_err(|_| DOS_ERR_BAD_FORMAT)?.find("sys-test.sys").ok_or(DOS_ERR_NOT_FOUND)?;
    let id = doskrnl_drv::load(e.data, b"", &[])?;
    let mut n = boot.child(ClientId(14), DOS_NS_SHARE)?;
    let listed = read_file(&mut n, "\\dev\\kdrv\\ctl")? == format!("{id} sys-test running\n").as_bytes();
    let (s, _) = n.walk("\\srv\\test")?;
    let r = syscall::mount(&mut n, s, "\\tdrv", DOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    let hello = read_file(&mut n, "\\tdrv\\hello")? == b"hello from a driver";
    let stats = String::from_utf8(read_file(&mut n, "\\dev\\kdrv\\sys-test\\stats")?).map_err(|_| DOS_ERR_BAD_FORMAT)?;
    let f: Vec<&str> = stats.split_whitespace().collect();
    // The mount's root fid open, its State block in pool.
    let held = f.len() == 7 && f[1] == "running" && f[3] == "1" && f[4] != "0";
    let busy = doskrnl_drv::unload(id, false) == Err(DOS_ERR_BUSY);
    let (c, _) = n.walk("\\dev\\kdrv\\ctl")?;
    n.open(c, ORDWR)?;
    let r = n.write(c, 0, format!("unload {id} force").as_bytes());
    n.clunk(c)?;
    r?;
    let gone = read_file(&mut n, "\\tdrv\\hello") == Err(DOS_ERR_UNLOADING)
        && n.walk("\\srv\\test").is_err()
        && read_file(&mut n, "\\dev\\kdrv\\ctl")?.is_empty();
    Ok(listed && hello && held && busy && gone)
}

fn proc_ok(boot: &Namespace) -> Result<bool, DosStatus> {
    let child = spawn_test(boot.child(ClientId(11), DOS_NS_SHARE)?, &["test", "spin"])?;
    let mut n = boot.child(ClientId(12), DOS_NS_SHARE)?;
    let dir = format!("\\proc\\{}\\", child.pid);
    let status = read_file(&mut n, &format!("{dir}status"))?;
    let mem = read_file(&mut n, &format!("{dir}mem"))?;
    let (f, _) = n.walk(&format!("{dir}ctl"))?;
    n.open(f, base_proto::OWRITE)?;
    n.write(f, 0, b"kill\n")?;
    n.clunk(f)?;
    let code = ps::wait_process(&child, 2_000_000_000)?;
    let mapped = core::str::from_utf8(&mem).ok().and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok());
    Ok(status == format!("{} 0 test running 1\n", child.pid).as_bytes() && mapped.is_some_and(|m| m > 0) && code == -1)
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
    // From here on the console lives as long as the kernel: \dev\cons
    // writes to it.
    let con: &'static Console = Box::leak(Box::new(con));
    let mut o = Out(con.get());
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

    doskrnl_sv_dev::set_console(con.get());
    ps::set_process_hook(&HOOKS);
    doskrnl_drv::init(&PUBLISHER, drv_log);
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
    let checks: [(&str, fn(&Namespace) -> Result<bool, DosStatus>); 6] = [
        ("dev", dev_ok),
        ("pipe", pipe_ok),
        ("srv post", post_ok),
        ("env vol", env_vol_ok),
        ("proc", proc_ok),
        ("net", net_ok),
    ];
    for (name, f) in checks {
        match f(&boot) {
            Ok(true) => {
                let _ = writeln!(o, "sv: {name} ok");
            }
            r => {
                let _ = writeln!(o, "sv: {name} {r:?}");
            }
        }
    }
    match drv_ok(&boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: load unload ok");
        }
        r => {
            let _ = writeln!(o, "drv: {r:?}");
        }
    }
    let _ = writeln!(o, "doskrnl halted");
    ts::exit()
}
