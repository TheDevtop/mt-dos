// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Self-checks of every layer, run before Phase 1 loads the boot drivers;
//! test-qemu waits for the line each one prints when it passes. They work
//! in namespaces of their own, copied from the kernel's.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use base_abi::{
    MTOS_BIND_REPLACE, MTOS_CAP_ALL, MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT, MTOS_ERR_BROKEN_PIPE, MTOS_ERR_BUSY,
    MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNLOADING, MTOS_ERR_UNSUPPORTED,
    MTOS_INVALID_FID, MTOS_NS_COPY, MTOS_NS_SHARE, MTOS_OK, MTOS_OP_READ, MTOS_WAIT_PRIVATE, MtCompletion, MtStatus,
    MT_KIND_DLL, MT_KIND_EXE,
};
use base_bootabi::{BootInfo, Bundle, HHDM_BASE, KERNEL_VIRT_BASE, MMIO_BASE};
use base_proto::{ClientId, OREAD, ORDWR, QID_DIR, QID_FILE, Qid, ReqCtx, Server, Stat, WalkResult};
use mtoskrnl_hal as hal;
use mtoskrnl_hal_core::{PhysAddr, Prot, VirtAddr, cpu};
use mtoskrnl_ke_ts as ts;
use mtoskrnl_ke_vm as vm;
use mtoskrnl_msg::{self as msg, ChannelId, Endpoint, KERNEL, Served};
use mtoskrnl_ns::{MtFid, Namespace};
use mtoskrnl_ps::{self as ps, Process, Startup};

use crate::{boot, syscall};

#[repr(C, align(4096))]
struct Page([u8; 4096]);

static mut TEST_PAGE: Page = Page([0; 4096]);
static mut TABLES: [Page; 3] = [Page([0; 4096]), Page([0; 4096]), Page([0; 4096])];

fn kphys(info: &BootInfo, va: usize) -> PhysAddr {
    PhysAddr(info.kernel_phys_base + (va as u64 - KERNEL_VIRT_BASE))
}

fn paging_ok(info: &BootInfo) -> bool {
    let root = vm::kernel_root();
    let page = (&raw mut TEST_PAGE) as usize;
    // SAFETY: the kernel root's tables are RAM in the HHDM.
    let pa = unsafe { cpu().translate(root, VirtAddr(page)) };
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
    let prot = Prot { write: true, exec: false, user: false, device: false };
    // SAFETY: alias lies in the unused upper MMIO window; it maps a kernel
    // page we own, so the alias cannot break anything.
    if unsafe { cpu().map_page(root, VirtAddr(alias), pa.unwrap(), prot, &mut alloc) }.is_err() {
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

// The interrupt controller, mapped by vm::map_mmio, answers.
fn mmio_ok() -> bool {
    hal::intc_version().is_some_and(|v| v != 0 && v != u32::MAX)
}

static STOP: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU32 = AtomicU32::new(0);
static DPC_ARG: AtomicUsize = AtomicUsize::new(0);
static TAG: AtomicU32 = AtomicU32::new(0);

fn finish() {
    DONE.fetch_add(1, Ordering::Release);
    let _ = ts::futex_wake(0, DONE.as_ptr() as usize, MTOS_WAIT_PRIVATE, u32::MAX);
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
    let c = MtCompletion { tag: TAG.load(Ordering::Relaxed) as u16, op: 0, flags: 0, status: 0, user_data: 7, bytes: 0, reserved: 0 };
    let _ = ts::ring_complete(tid as ts::Tid, c);
}

fn sleep_ok() -> bool {
    let t0 = cpu().monotonic_ns();
    ts::sleep(20_000_000);
    cpu().monotonic_ns() - t0 >= 20_000_000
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
        if ts::futex_wait(0, DONE.as_ptr() as usize, MTOS_WAIT_PRIVATE, &same, 2_000_000_000).is_err() {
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
    let mut out = [MtCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 4];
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

    fn is_file(&self, fid: u32) -> Result<bool, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }
}

impl Server for OneFile {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == base_proto::PROTO_VERSION { base_proto::PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, false);
        Ok(OneFile::qid(false))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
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
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        Ok((OneFile::qid(self.is_file(fid)?), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if !self.is_file(fid)? {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let d = &self.data[(offset as usize).min(self.data.len())..];
        let n = d.len().min(out.len());
        out[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        let file = self.is_file(fid)?;
        out.qid = OneFile::qid(file);
        out.size = if file { self.data.len() as u64 } else { 0 };
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, _: u32) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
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

fn read_hello(n: &mut Namespace, path: &str) -> Result<Vec<u8>, MtStatus> {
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
    n.mount(c, "\\test", MTOS_BIND_REPLACE, b"").is_ok() && read_hello(&mut n, "\\TEST\\hello").as_deref() == Ok(HELLO)
}

fn async_ok(n: &mut Namespace, c: ChannelId) -> bool {
    n.mount(c, "\\late", MTOS_BIND_REPLACE, b"").is_ok() && read_hello(n, "\\late\\hello").as_deref() == Ok(HELLO)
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
    let mut out = [MtCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 1];
    let ok = matches!(ts::wait_many(&mut out, 2_000_000_000), Ok(1))
        && (out[0].tag, out[0].op, out[0].status, out[0].user_data) == (tag, MTOS_OP_READ, MTOS_OK, 99)
        && msg::take_bounce(ts::current(), tag).is_some_and(|b| b.data == HELLO[6..] && b.dest == 0x1000);
    let _ = n.clunk(f);
    ok
}

/// A minimal MtOS image: one R|X PT_LOAD over the whole file, a note of
/// kind, and code at 0x100 (also the entry).
fn test_elf(kind: u32, code: &[u8]) -> Vec<u8> {
    const CODE: usize = 0x100;
    let mut b = vec![0u8; CODE + code.len()];
    let len = b.len() as u64;
    let mut put = |off: usize, v: &[u8]| b[off..off + v.len()].copy_from_slice(v);
    put(0, &[0x7f, b'E', b'L', b'F', 2, 1, 1]);
    put(16, &3u16.to_le_bytes());
    put(18, &hal::ELF_MACHINE.to_le_bytes());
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
    put(176, &5u32.to_le_bytes());
    put(180, &8u32.to_le_bytes());
    put(184, &kind.to_le_bytes());
    put(188, b"MTOS\0\0\0\0");
    put(196, &1u32.to_le_bytes());
    put(CODE, code);
    b
}

// Runs the test exe with argv under a kernel process owning ns.
fn spawn_test(mut ns: Namespace, argv: &[&str]) -> Result<Arc<Process>, MtStatus> {
    let exe: &'static [u8] = Vec::leak(test_elf(MT_KIND_EXE, hal::USER_UNDEF));
    let chan = msg::open_channel(Arc::new(Served::new(OneFile::new("test.exe", exe))))?;
    ns.mount(chan, "\\t", MTOS_BIND_REPLACE, b"")?;
    let (fid, _) = ns.walk("\\t\\test.exe")?;
    ns.open(fid, OREAD)?;
    let k = ps::kernel_process(ns)?;
    let argv = argv.iter().map(|a| a.as_bytes().to_vec()).collect();
    let s = Startup { flags: 0, argv, cwd: String::new(), std: [MTOS_INVALID_FID; 3] };
    let (_, child) = ps::create_process(&k, fid, &s, MTOS_NS_SHARE, MTOS_CAP_ALL)?;
    Ok(child)
}

fn user_process() -> Result<i32, MtStatus> {
    ps::load_mtdll(&test_elf(MT_KIND_DLL, hal::user_test()))?;
    let child = spawn_test(Namespace::new(KERNEL), &["test"])?;
    ps::wait_process(&child, 5_000_000_000)
}

fn read_file(n: &mut Namespace, path: &str) -> Result<Vec<u8>, MtStatus> {
    let (f, _) = n.walk(path)?;
    let r = n.open(f, OREAD).and_then(|_| n.read(f, 0, 512));
    n.clunk(f)?;
    r
}

// Starts an async read of fid that must not complete yet, runs poke, and
// returns what the read then got.
fn read_later(n: &Namespace, fid: MtFid, poke: impl FnOnce()) -> Result<Vec<u8>, MtStatus> {
    let f = n.io.fids.get(fid)?;
    let tag = ts::ring_reserve()?;
    if let Err(e) = msg::read_async(f.chan, n.client, f.sfid, 0, 64, tag, 5, 0) {
        ts::ring_cancel(tag);
        return Err(e);
    }
    let mut out = [MtCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 }; 1];
    if ts::wait_many(&mut out, 0) != Err(base_abi::MTOS_ERR_TIMEOUT) {
        return Err(MTOS_ERR_ACCESS);
    }
    poke();
    if ts::wait_many(&mut out, 2_000_000_000)? != 1 || out[0].status != MTOS_OK {
        return Err(out[0].status);
    }
    Ok(msg::take_bounce(ts::current(), tag).map(|b| b.data).unwrap_or_default())
}

fn dev_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(5), MTOS_NS_COPY)?;
    let zero = read_file(&mut n, "\\dev\\zero")? == [0; 512];
    let null = read_file(&mut n, "\\dev\\null")?.is_empty();
    let (c, _) = n.walk("\\dev\\cons")?;
    n.open(c, ORDWR)?;
    let line = read_later(&n, c, || mtoskrnl_sv_dev::input(b"typed\r"))?;
    Ok(zero && null && line == b"typed\n")
}

// \dev\dt lists what the HAL found and, where that is anything, the
// console UART among it, with its compatible and interrupts.
fn dt_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(5), MTOS_NS_COPY)?;
    let (f, _) = n.walk("\\dev\\dt")?;
    n.open(f, OREAD)?;
    let mut d = Vec::new();
    loop {
        let b = n.read(f, d.len() as u64, 512)?;
        if b.is_empty() {
            break;
        }
        d.extend_from_slice(&b);
    }
    n.clunk(f)?;
    let all = names(&d)?;
    if all.len() != hal::dt_devices().len() {
        return Ok(false);
    }
    if all.is_empty() {
        return Ok(true);
    }
    let uart = format!("{:#x} ", info.early_uart_phys);
    for d in all {
        if !read_file(&mut n, &format!("\\dev\\dt\\{d}\\reg"))?.starts_with(uart.as_bytes()) {
            continue;
        }
        let c = read_file(&mut n, &format!("\\dev\\dt\\{d}\\compatible"))?;
        let i = read_file(&mut n, &format!("\\dev\\dt\\{d}\\interrupts"))?;
        return Ok(!c.is_empty() && !i.is_empty());
    }
    Ok(false)
}

fn pipe_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(6), MTOS_NS_COPY)?;
    let (a, b) = syscall::pipe(&mut n)?;
    n.write(a, 0, b"ping")?;
    let ping = n.read(b, 0, 64)? == b"ping";
    let pong = read_later(&n, a, || {
        let _ = n.write(b, 0, b"pong");
    })? == b"pong";
    n.clunk(a)?;
    let eof = n.read(b, 0, 64)?.is_empty() && n.write(b, 0, b"x") == Err(MTOS_ERR_BROKEN_PIPE);
    n.clunk(b)?;
    Ok(ping && pong && eof)
}

static WORKER: ts::Mutex<Option<(Namespace, MtFid)>> = ts::Mutex::new(16, None);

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
            let r = base_proto::serve(&mut srv, ReqCtx { client: KERNEL, tag: 0 }, &req);
            if n.write(fid, 0, &r).is_err() {
                return;
            }
        }
    }
}

fn post_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(7), MTOS_NS_COPY)?;
    let (a, b) = syscall::pipe(&mut n)?;
    let mut w = boot.child(ClientId(8), MTOS_NS_COPY)?;
    let wa = w.adopt(&n, a)?;
    n.clunk(a)?;
    *WORKER.lock() = Some((w, wa));
    ts::spawn(post_worker, 0)?;
    syscall::post_srv(&n, "hello", b)?;
    n.clunk(b)?;
    let (s, _) = n.walk("\\srv\\hello")?;
    let r = syscall::mount(&mut n, s, "\\posted", MTOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    Ok(read_hello(&mut n, "\\posted\\hello")? == HELLO)
}

fn env_vol_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(9), MTOS_NS_COPY)?;
    let (d, _) = n.walk("\\env")?;
    let (f, _, _) = n.create(d, "path", ORDWR, QID_FILE)?;
    n.write(f, 0, b"C:\\bin")?;
    mtoskrnl_sv_env::fork(ClientId(9), ClientId(10));
    let mut m = boot.child(ClientId(10), MTOS_NS_COPY)?;
    let env = read_file(&mut m, "\\env\\path")? == b"C:\\bin";
    let c = msg::open_channel(Arc::new(Served::new(OneFile::new("README.TXT", HELLO))))?;
    m.mount(c, "C:\\", MTOS_BIND_REPLACE, b"")?;
    let v = read_file(&mut m, "\\vol\\")?;
    Ok(env && Stat::decode(&v)?.0.name() == "C")
}

// Opens path read-write and returns it with what reading it gives.
fn open_rw(n: &mut Namespace, path: &str) -> Result<(MtFid, String), MtStatus> {
    let (f, _) = n.walk(path)?;
    n.open(f, ORDWR)?;
    let s = String::from_utf8(n.read(f, 0, 64)?).map_err(|_| MTOS_ERR_ACCESS)?;
    Ok((f, s))
}

// A TCP connection over loopback, set up and used the Plan 9 way.
fn net_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let mut n = boot.child(ClientId(13), MTOS_NS_COPY)?;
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
fn drv_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = unsafe { boot::bundle(info) };
    let e = Bundle::parse(b).map_err(|_| MTOS_ERR_BAD_FORMAT)?.find("sys-test.sys").ok_or(MTOS_ERR_NOT_FOUND)?;
    let id = mtoskrnl_drv::load(e.data, b"", &[])?;
    let mut n = boot.child(ClientId(14), MTOS_NS_COPY)?;
    let listed = read_file(&mut n, "\\dev\\kdrv\\ctl")? == format!("{id} sys-test running\n").as_bytes();
    let (s, _) = n.walk("\\srv\\test")?;
    let r = syscall::mount(&mut n, s, "\\tdrv", MTOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    let hello = read_file(&mut n, "\\tdrv\\hello")? == b"hello from a driver";
    let stats = String::from_utf8(read_file(&mut n, &format!("\\dev\\kdrv\\sys-test.{id}\\stats"))?).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
    let f: Vec<&str> = stats.split_whitespace().collect();
    // The mount's root fid open, its State block in pool.
    let held = f.len() == 7 && f[1] == "running" && f[3] == "1" && f[4] != "0";
    let busy = mtoskrnl_drv::unload(id, false) == Err(MTOS_ERR_BUSY);
    let (c, _) = n.walk("\\dev\\kdrv\\ctl")?;
    n.open(c, ORDWR)?;
    let r = n.write(c, 0, format!("unload {id} force").as_bytes());
    n.clunk(c)?;
    r?;
    let gone = read_file(&mut n, "\\tdrv\\hello") == Err(MTOS_ERR_UNLOADING)
        && n.walk("\\srv\\test").is_err()
        && read_file(&mut n, "\\dev\\kdrv\\ctl")?.is_empty();
    Ok(listed && hello && held && busy && gone)
}

// sys-virtio-blk.sys from the boot bundle: LBA 1 of \srv\blk0\data is
// the disk's GPT header. Unloaded again, for Phase 1 to load.
fn blk_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = unsafe { boot::bundle(info) };
    let e = Bundle::parse(b).map_err(|_| MTOS_ERR_BAD_FORMAT)?.find("sys-virtio-blk.sys").ok_or(MTOS_ERR_NOT_FOUND)?;
    let id = mtoskrnl_drv::load(e.data, b"transport=auto", &[])?;
    let mut n = boot.child(ClientId(15), MTOS_NS_COPY)?;
    let r = (|| {
        let (s, _) = n.walk("\\srv\\blk0")?;
        let r = syscall::mount(&mut n, s, "\\blk", MTOS_BIND_REPLACE, b"");
        n.clunk(s)?;
        r?;
        let (f, _) = n.walk("\\blk\\data")?;
        let r = n.open(f, OREAD).and_then(|_| n.read(f, 512, 512));
        n.clunk(f)?;
        r
    })();
    mtoskrnl_drv::unload(id, true)?;
    Ok(r?.starts_with(b"EFI PART"))
}

// What xtask puts in C:\README.TXT.
const README: &[u8] = b"Welcome to MTOS.\n";

// The names a directory read gives.
fn names(d: &[u8]) -> Result<Vec<String>, MtStatus> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < d.len() {
        let (st, n) = Stat::decode(&d[at..])?;
        v.push(String::from(st.name()));
        at += n;
    }
    Ok(v)
}

// C:\README.TXT reads back and the root lists; a long-named file is
// made, written, found again in another case, read and removed; a reserved
// device name is refused.
fn fat_use(n: &mut Namespace) -> Result<bool, MtStatus> {
    let (s, _) = n.walk("\\srv\\fat0")?;
    let r = syscall::mount(n, s, "\\fat", MTOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    let readme = read_file(n, "\\fat\\README.TXT")? == README;
    let root = names(&read_file(n, "\\fat\\")?)?;
    let listed = ["README.TXT", "EFI", "MTOS"].iter().all(|x| root.iter().any(|r| r == x));
    let (d, _) = n.walk("\\fat")?;
    let refused = n.create(d, "con.txt", ORDWR, QID_FILE).err() == Some(MTOS_ERR_INVALID_ARG);
    let (f, _, _) = n.create(d, "Scratch File.txt", ORDWR, QID_FILE)?;
    n.clunk(d)?;
    let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
    let w = n.write(f, 0, &data);
    n.clunk(f)?;
    w?;
    let (g, _) = n.walk("\\fat\\SCRATCH FILE.TXT")?;
    let back = n.open(g, OREAD).and_then(|_| n.read(g, 0, 8192));
    n.remove(g)?;
    let gone = n.walk("\\fat\\scratch file.txt").is_err();
    Ok(readme && listed && refused && back? == data && gone)
}

// sys-fat.sys over sys-virtio-blk.sys, both from the boot bundle, then
// unloaded again for Phase 1 to load.
fn fat_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = Bundle::parse(unsafe { boot::bundle(info) }).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
    let find = |name| b.find(name).ok_or(MTOS_ERR_NOT_FOUND);
    let blk = mtoskrnl_drv::load(find("sys-virtio-blk.sys")?.data, b"transport=auto", &[])?;
    let fat = match find("sys-fat.sys").and_then(|e| mtoskrnl_drv::load(e.data, b"blk=blk0;part=auto", &[])) {
        Ok(id) => id,
        Err(e) => {
            let _ = mtoskrnl_drv::unload(blk, true);
            return Err(e);
        }
    };
    let r = fat_use(&mut boot.child(ClientId(16), MTOS_NS_COPY)?);
    let u = mtoskrnl_drv::unload(fat, true).and(mtoskrnl_drv::unload(blk, true));
    let r = r?;
    u?;
    Ok(r)
}

// sys-ps2kbd.sys from the boot bundle, on IRQ 1: once this says it is
// ready, xtask types "hi" and Enter into QEMU's keyboard, and the line
// comes back through \dev\cons.
fn kbd_ok(o: &mut impl Write, boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = Bundle::parse(unsafe { boot::bundle(info) }).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
    let e = b.find("sys-ps2kbd.sys").ok_or(MTOS_ERR_NOT_FOUND)?;
    let id = mtoskrnl_drv::load(e.data, b"", &[0x60, 0x64])?;
    let mut n = boot.child(ClientId(17), MTOS_NS_COPY)?;
    let r = (|| {
        let (c, _) = n.walk("\\dev\\cons")?;
        let r = n.open(c, OREAD).and_then(|_| {
            let _ = writeln!(o, "kbd: ready");
            n.read(c, 0, 64)
        });
        n.clunk(c)?;
        r
    })();
    mtoskrnl_drv::unload(id, true)?;
    Ok(r? == b"hi\n")
}

// sys-xhci.sys from the boot bundle, on QEMU's xHCI holding a full-speed
// hub with a mouse on it, and a USB stick.
fn xhci_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = Bundle::parse(unsafe { boot::bundle(info) }).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
    let e = b.find("sys-xhci.sys").ok_or(MTOS_ERR_NOT_FOUND)?;
    let id = mtoskrnl_drv::load(e.data, b"", &[])?;
    let r = boot.child(ClientId(18), MTOS_NS_COPY).and_then(|mut n| usb_use(&mut n));
    mtoskrnl_drv::unload(id, true)?;
    r
}

// The class of the first interface in desc: a device descriptor, then its
// configuration's.
fn iface_class(desc: &[u8]) -> Option<u8> {
    let mut at = 18;
    while at + 1 < desc.len() && desc[at] >= 2 {
        if desc[at + 1] == 4 {
            return desc.get(at + 5).copied();
        }
        at += desc[at] as usize;
    }
    None
}

// The hub is listed; the mouse's interrupt endpoint has nothing to say;
// the stick's device descriptor reads again through ep0, and it answers a
// SCSI INQUIRY over its bulk endpoints (Bulk-Only Transport).
fn usb_use(n: &mut Namespace) -> Result<bool, MtStatus> {
    let (s, _) = n.walk("\\srv\\usb0")?;
    let r = syscall::mount(n, s, "\\usb", MTOS_BIND_REPLACE, b"");
    n.clunk(s)?;
    r?;
    let (mut hub, mut mouse, mut stick) = (false, None, None);
    for d in names(&read_file(n, "\\usb")?)? {
        let desc = read_file(n, &format!("\\usb\\{d}\\desc"))?;
        hub |= desc.get(4) == Some(&9);
        match iface_class(&desc) {
            Some(3) => mouse = Some(d),
            Some(8) => stick = Some((d, desc)),
            _ => {}
        }
    }
    let (Some(m), Some((s, desc))) = (mouse, stick) else {
        return Ok(false);
    };
    let ep = |n: &mut Namespace, d: &str, dir: &str| -> Result<String, MtStatus> {
        let e = names(&read_file(n, &format!("\\usb\\{d}"))?)?;
        let e = e.into_iter().find(|e| e.starts_with("ep") && e != "ep0" && e.ends_with(dir));
        Ok(format!("\\usb\\{d}\\{}", e.ok_or(MTOS_ERR_NOT_FOUND)?))
    };
    let intr = ep(n, &m, "in")?;
    let quiet = read_file(n, &intr) == Err(MTOS_ERR_TIMEOUT);

    let (f, _) = n.walk(&format!("\\usb\\{s}\\ep0"))?;
    let r = n.open(f, ORDWR).and_then(|_| n.write(f, 0, &[0x80, 6, 0, 1, 0, 0, 18, 0])).and_then(|_| n.read(f, 0, 64));
    n.clunk(f)?;
    let ep0 = r? == desc[..18];

    let mut cbw = [0u8; 31];
    cbw[..4].copy_from_slice(b"USBC");
    cbw[4] = 7;
    cbw[8] = 36;
    cbw[12] = 0x80;
    cbw[14] = 6;
    cbw[15..21].copy_from_slice(&[0x12, 0, 0, 0, 36, 0]);
    let out = ep(n, &s, "out")?;
    let (f, _) = n.walk(&out)?;
    let r = n.open(f, base_proto::OWRITE).and_then(|_| n.write(f, 0, &cbw));
    n.clunk(f)?;
    r?;
    let bulk_in = ep(n, &s, "in")?;
    let inquiry = read_file(n, &bulk_in)?;
    let csw = read_file(n, &bulk_in)?;
    let inquired = inquiry.len() == 36 && &inquiry[8..12] == b"QEMU";
    let passed = csw.len() == 13 && &csw[..4] == b"USBS" && csw[12] == 0;
    Ok(hub && quiet && ep0 && inquired && passed)
}

// sys-usbstor.sys as blk1 over sys-xhci.sys, both from the boot bundle,
// on QEMU's USB stick: a copy of the disk. Its GPT header reads, a block
// in the gap before the backup GPT takes a write and reads it back, and
// sys-fat on it reads C:\README.TXT.
fn usbstor_ok(boot: &Namespace, info: &BootInfo) -> Result<bool, MtStatus> {
    // SAFETY: the checks run before Phase 1 reclaims the bundle.
    let b = Bundle::parse(unsafe { boot::bundle(info) }).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
    let drivers: [(&str, &[u8]); 3] = [
        ("sys-xhci.sys", b""),
        ("sys-usbstor.sys", b"usb=usb0;srv=blk1;dev=auto"),
        ("sys-fat.sys", b"blk=blk1;part=auto"),
    ];
    let mut ids = Vec::new();
    let r = (|| {
        for (name, cfg) in drivers {
            ids.push(mtoskrnl_drv::load(b.find(name).ok_or(MTOS_ERR_NOT_FOUND)?.data, cfg, &[])?);
        }
        stick_use(&mut boot.child(ClientId(19), MTOS_NS_COPY)?)
    })();
    let u = ids.iter().rev().fold(Ok(()), |a, id| a.and(mtoskrnl_drv::unload(*id, true)));
    let r = r?;
    u?;
    Ok(r)
}

fn stick_use(n: &mut Namespace) -> Result<bool, MtStatus> {
    for (srv, at) in [("\\srv\\blk1", "\\stick"), ("\\srv\\fat0", "\\stickfs")] {
        let (s, _) = n.walk(srv)?;
        let r = syscall::mount(n, s, at, MTOS_BIND_REPLACE, b"");
        n.clunk(s)?;
        r?;
    }
    let bsize = read_file(n, "\\stick\\bsize")? == b"512\n";
    let (f, _) = n.walk("\\stick\\data")?;
    let r = (|| -> Result<bool, MtStatus> {
        n.open(f, ORDWR)?;
        let at = n.stat(f)?.size - 64 * 512;
        let gpt = n.read(f, 512, 512)?;
        let block: Vec<u8> = (0..512u32).map(|i| (i * 7) as u8).collect();
        n.write(f, at, &block)?;
        Ok(gpt.starts_with(b"EFI PART") && n.read(f, at, 512)? == block)
    })();
    n.clunk(f)?;
    let readme = read_file(n, "\\stickfs\\README.TXT")? == README;
    Ok(bsize && r? && readme)
}

fn proc_ok(boot: &Namespace) -> Result<bool, MtStatus> {
    let child = spawn_test(boot.child(ClientId(11), MTOS_NS_COPY)?, &["test", "spin"])?;
    let mut n = boot.child(ClientId(12), MTOS_NS_COPY)?;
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

/// Runs every check, printing a line for each that passes. boot is the
/// kernel's namespace with Phase 1's servers mounted.
pub fn run(o: &mut impl Write, boot: &Namespace, info: &BootInfo) {
    let mut buf = [0u8; 8];
    let low = cpu().copy_from_user(&mut buf, VirtAddr(0x1000));
    let high = cpu().copy_from_user(&mut buf, VirtAddr(KERNEL_VIRT_BASE as usize));
    if low == Err(MTOS_ERR_ACCESS) && high == Err(MTOS_ERR_ACCESS) {
        let _ = writeln!(o, "hal: user copy fixup ok");
    }
    if paging_ok(info) {
        let _ = writeln!(o, "hal: paging ok");
    }
    if heap_ok() {
        let _ = writeln!(o, "vm: heap ok");
    }
    if dma_ok() {
        let _ = writeln!(o, "vm: dma ok");
    }
    if mmio_ok() {
        let _ = writeln!(o, "vm: mmio ok");
    }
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
    let checks: [(&str, fn(&Namespace) -> Result<bool, MtStatus>); 6] = [
        ("dev", dev_ok),
        ("pipe", pipe_ok),
        ("srv post", post_ok),
        ("env vol", env_vol_ok),
        ("proc", proc_ok),
        ("net", net_ok),
    ];
    for (name, f) in checks {
        match f(boot) {
            Ok(true) => {
                let _ = writeln!(o, "sv: {name} ok");
            }
            r => {
                let _ = writeln!(o, "sv: {name} {r:?}");
            }
        }
    }
    match dt_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "sv: dt ok");
        }
        r => {
            let _ = writeln!(o, "sv: dt {r:?}");
        }
    }
    match drv_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: load unload ok");
        }
        r => {
            let _ = writeln!(o, "drv: {r:?}");
        }
    }
    match blk_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: virtio-blk ok");
        }
        r => {
            let _ = writeln!(o, "drv: virtio-blk {r:?}");
        }
    }
    match fat_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: fat ok");
        }
        r => {
            let _ = writeln!(o, "drv: fat {r:?}");
        }
    }
    match kbd_ok(o, boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: ps2kbd ok");
        }
        r => {
            let _ = writeln!(o, "drv: ps2kbd {r:?}");
        }
    }
    match xhci_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: xhci ok");
        }
        r => {
            let _ = writeln!(o, "drv: xhci {r:?}");
        }
    }
    match usbstor_ok(boot, info) {
        Ok(true) => {
            let _ = writeln!(o, "drv: usbstor ok");
        }
        r => {
            let _ = writeln!(o, "drv: usbstor {r:?}");
        }
    }
}
