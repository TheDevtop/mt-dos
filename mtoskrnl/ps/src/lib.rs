// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Processes and threads: MtCreateProcess (16A, 25A), user stacks,
//! startup info, handles, waits and kernel-assisted exit.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod startup;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

use base_abi::{
    MTOS_CAP_ALL, MTOS_CAP_SPAWN, MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT, MTOS_ERR_CANCELLED, MTOS_ERR_INVALID_ARG,
    MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_INVALID_FID, MTOS_PROT_EXEC, MTOS_PROT_READ, MTOS_PROT_WRITE,
    MTOS_TIMEOUT_INFINITE, MTOS_WAIT_PRIVATE, MtStatus, MT_KIND_DLL, MT_KIND_EXE,
};
use base_proto::{ClientId, OREAD};
use base_rtl::elf64::{self, PF_R, PF_W, PF_X, PT_LOAD};
use mtoskrnl_hal_core::cpu;
use mtoskrnl_ke_ts::{self as ts, Mutex, Tid};
use mtoskrnl_mm::{AddressSpace, Image, PAGE, Section, Seg};
use mtoskrnl_ns::{MtFid, Namespace};

pub use startup::Startup;

#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = elf64::EM_X86_64;
#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = elf64::EM_AARCH64;

/// Thread 0's stack, and MtCreateThread's when it asks for 0.
pub const STACK_SIZE: usize = 1024 * 1024;
const STACK_MAX: usize = 256 * 1024 * 1024;
const HANDLE_MAX: usize = 4096;
// Executables are read whole into the kernel before they are mapped.
const IMAGE_MAX: u64 = 64 * 1024 * 1024;

#[derive(Clone)]
pub enum Handle {
    Process(Arc<Process>),
    Thread(Arc<Thread>),
    Section(Arc<Section>),
}

pub struct ProcState {
    pub ns: Namespace,
    // None once the process has exited.
    space: Option<Arc<AddressSpace>>,
    handles: BTreeMap<u64, Handle>,
    next: u64,
}

impl ProcState {
    pub fn space(&self) -> Result<Arc<AddressSpace>, MtStatus> {
        self.space.clone().ok_or(MTOS_ERR_CANCELLED)
    }

    pub fn insert(&mut self, h: Handle) -> Result<u64, MtStatus> {
        if self.handles.len() >= HANDLE_MAX {
            return Err(MTOS_ERR_NO_MEM);
        }
        self.next += 1;
        self.handles.insert(self.next, h);
        Ok(self.next)
    }

    pub fn get(&self, h: u64) -> Result<Handle, MtStatus> {
        self.handles.get(&h).cloned().ok_or(MTOS_ERR_INVALID_ARG)
    }

    pub fn close(&mut self, h: u64) -> Result<(), MtStatus> {
        self.handles.remove(&h).map(|_| ()).ok_or(MTOS_ERR_INVALID_ARG)
    }
}

pub struct Process {
    pub pid: u64,
    pub ppid: u64,
    /// argv[0] at creation.
    pub name: String,
    pub caps: u32,
    // Rank 10: outer syscall serialization (mtoskrnl-design.md §4.1).
    pub state: Mutex<ProcState>,
    // For \proc\ without the state lock, which a syscall holds while it
    // waits on a message.
    space: Weak<AddressSpace>,
    live: AtomicU32,
    exiting: AtomicBool,
    code: AtomicI32,
    done: AtomicU32,
}

impl Process {
    pub fn client(&self) -> ClientId {
        ClientId(self.pid)
    }

    pub fn threads(&self) -> u32 {
        self.live.load(Ordering::Acquire)
    }

    pub fn exiting(&self) -> bool {
        self.exiting.load(Ordering::Acquire)
    }

    /// (address space claimed, of it mapped), in bytes; zeros once exited.
    pub fn usage(&self) -> (usize, usize) {
        self.space.upgrade().map_or((0, 0), |s| s.usage())
    }
}

/// Told about every process start and end, outside any lock: how \env\
/// gives a child a copy of its parent's environment.
pub trait ProcessHook: Sync {
    /// child is about to run its first thread.
    fn spawned(&self, parent: ClientId, child: ClientId);
    /// The last thread of client has exited.
    fn exited(&self, client: ClientId);
}

// Rank 11, like THREADS, but never held with it or anything else.
static HOOK: Mutex<Option<&'static dyn ProcessHook>> = Mutex::new(11, None);

pub fn set_process_hook(h: &'static dyn ProcessHook) {
    *HOOK.lock() = Some(h);
}

fn hook() -> Option<&'static dyn ProcessHook> {
    *HOOK.lock()
}

pub struct Thread {
    pub tid: Tid,
    pub process: Arc<Process>,
    // The user stack: guard page and stack, unmapped when the thread exits.
    stack: (usize, usize),
    code: AtomicI32,
    done: AtomicU32,
}

// Rank 11: taken under a process lock, never around one. Held across
// spawn so a new thread is registered before it can trap.
static THREADS: Mutex<BTreeMap<Tid, Arc<Thread>>> = Mutex::new(11, BTreeMap::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);

/// The ps thread running now, if it is a user thread.
pub fn current() -> Option<Arc<Thread>> {
    THREADS.lock().get(&ts::current()).cloned()
}

/// The processes with a live thread, by pid.
pub fn processes() -> Vec<Arc<Process>> {
    let mut v: Vec<Arc<Process>> = THREADS.lock().values().map(|t| t.process.clone()).collect();
    v.sort_by_key(|p| p.pid);
    v.dedup_by_key(|p| p.pid);
    v
}

pub fn process(pid: u64) -> Option<Arc<Process>> {
    THREADS.lock().values().find(|t| t.process.pid == pid).map(|t| t.process.clone())
}

/// The kernel itself as a process (pid 0, all capabilities, no threads):
/// the parent of the first user process.
pub fn kernel_process(ns: Namespace) -> Result<Arc<Process>, MtStatus> {
    let space = AddressSpace::new()?;
    let weak = Arc::downgrade(&space);
    let st = ProcState { ns, space: Some(space), handles: BTreeMap::new(), next: 0 };
    Ok(Arc::new(Process {
        pid: 0,
        ppid: 0,
        name: String::from("mtoskrnl.exe"),
        caps: MTOS_CAP_ALL,
        state: Mutex::new(10, st),
        space: weak,
        live: AtomicU32::new(0),
        exiting: AtomicBool::new(false),
        code: AtomicI32::new(0),
        done: AtomicU32::new(0),
    }))
}

fn prot_of(flags: u32) -> u32 {
    let mut p = 0;
    if flags & PF_R != 0 {
        p |= MTOS_PROT_READ;
    }
    if flags & PF_W != 0 {
        p |= MTOS_PROT_WRITE;
    }
    if flags & PF_X != 0 {
        p |= MTOS_PROT_EXEC;
    }
    p
}

/// Validates bytes as an MtOS image of kind and makes its file section.
pub fn image(bytes: &[u8], kind: u32) -> Result<Image, MtStatus> {
    let elf = elf64::parse(bytes, MACHINE, kind)?;
    let segs: Vec<Seg> = elf
        .segments()
        .filter(|p| p.p_type == PT_LOAD)
        .map(|p| Seg { vaddr: p.p_vaddr, memsz: p.p_memsz, offset: p.p_offset, filesz: p.p_filesz, prot: prot_of(p.p_flags) })
        .collect();
    if segs.is_empty() {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let section = Section::file(bytes.len() as u64, MTOS_PROT_READ | MTOS_PROT_WRITE, &mut &bytes[..])?;
    Ok(Image { section, segs, entry: elf.entry })
}

/// Validates and caches C:\MTOS\Library\mtos.dll, which every new process maps.
pub fn load_mtdll(bytes: &[u8]) -> Result<(), MtStatus> {
    mtoskrnl_mm::set_mtdll(image(bytes, MT_KIND_DLL)?);
    Ok(())
}

/// Where vaddr 0 of img lands when mapped at base.
fn bias(img: &Image, base: usize) -> usize {
    let min = img.segs.iter().map(|s| s.vaddr).min().unwrap_or(0) / PAGE as u64 * PAGE as u64;
    base.wrapping_sub(min as usize)
}

/// The whole of the file open as fid, at most IMAGE_MAX bytes: an image
/// to load.
pub fn read_all(ns: &Namespace, fid: MtFid) -> Result<Vec<u8>, MtStatus> {
    let size = ns.stat(fid)?.size;
    if size > IMAGE_MAX {
        return Err(MTOS_ERR_NO_MEM);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(size as usize).map_err(|_| MTOS_ERR_NO_MEM)?;
    while (out.len() as u64) < size {
        let d = ns.read(fid, out.len() as u64, (size - out.len() as u64).min(u32::MAX as u64) as u32)?;
        if d.is_empty() {
            break;
        }
        out.extend_from_slice(&d[..d.len().min(size as usize - out.len())]);
    }
    Ok(out)
}

/// Reserves a guard page plus size bytes and maps the stack above the
/// guard. Returns (reservation start, its length).
fn user_stack(space: &AddressSpace, size: usize) -> Result<(usize, usize), MtStatus> {
    let size = size.checked_next_multiple_of(PAGE).ok_or(MTOS_ERR_INVALID_ARG)?;
    let base = space.reserve(size + PAGE, PAGE)?;
    let s = Section::anon(size as u64, MTOS_PROT_READ | MTOS_PROT_WRITE)?;
    if let Err(e) = space.map(&s, 0, size, MTOS_PROT_READ | MTOS_PROT_WRITE, Some(base + PAGE)) {
        let _ = space.unmap(base, size + PAGE);
        return Err(e);
    }
    Ok((base, size + PAGE))
}

fn start_thread(p: &Arc<Process>, space: &AddressSpace, entry: usize, stack: (usize, usize), a0: usize, a1: usize) -> Result<Arc<Thread>, MtStatus> {
    // The ABI's entry state: as if just called, rsp + 8 16-byte aligned.
    let sp = stack.0 + stack.1 - 8;
    let mut reg = THREADS.lock();
    let tid = ts::spawn_user(space.root(), entry, sp, a0, a1)?;
    let t = Arc::new(Thread { tid, process: p.clone(), stack, code: AtomicI32::new(0), done: AtomicU32::new(0) });
    p.live.fetch_add(1, Ordering::AcqRel);
    reg.insert(tid, t.clone());
    Ok(t)
}

/// MtCreateProcess: starts exe_fid (an MT_KIND_EXE opened read-only in
/// parent's namespace) with thread 0 at mtos.dll's entry,
/// LdrInitializeThunk, given rdi = the child's MtStartupInfo and rsi =
/// where the exe's vaddr 0 is mapped. Returns the parent's handle to it.
pub fn create_process(
    parent: &Arc<Process>,
    exe_fid: MtFid,
    startup: &Startup,
    ns_flags: u32,
    cap_mask: u32,
) -> Result<(u64, Arc<Process>), MtStatus> {
    if parent.caps & MTOS_CAP_SPAWN == 0 {
        return Err(MTOS_ERR_ACCESS);
    }
    let caps = parent.caps & cap_mask;
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let (bytes, mut ns, std) = {
        let st = parent.state.lock();
        let f = st.ns.io.fids.get(exe_fid)?;
        if !f.open || f.mode & 3 != OREAD {
            return Err(MTOS_ERR_ACCESS);
        }
        let bytes = read_all(&st.ns, exe_fid)?;
        let mut ns = st.ns.child(ClientId(pid), ns_flags)?;
        let mut std = [MTOS_INVALID_FID; 3];
        for (i, &fid) in startup.std.iter().enumerate() {
            if fid != MTOS_INVALID_FID {
                match ns.adopt(&st.ns, fid) {
                    Ok(f) => std[i] = f,
                    Err(e) => {
                        ns.close();
                        return Err(e);
                    }
                }
            }
        }
        (bytes, ns, std)
    };
    let r = build(caps, &bytes, &mut ns, startup, std);
    let (space, entry, a0, a1) = match r {
        Ok(x) => x,
        Err(e) => {
            ns.close();
            return Err(e);
        }
    };
    let st = ProcState { ns, space: Some(space.clone()), handles: BTreeMap::new(), next: 0 };
    let name = startup.argv.first().map(|a| String::from_utf8_lossy(a).into_owned()).unwrap_or_default();
    let p = Arc::new(Process {
        pid,
        ppid: parent.pid,
        name,
        caps,
        state: Mutex::new(10, st),
        space: Arc::downgrade(&space),
        live: AtomicU32::new(0),
        exiting: AtomicBool::new(false),
        code: AtomicI32::new(0),
        done: AtomicU32::new(0),
    });
    let stack = match user_stack(&space, STACK_SIZE) {
        Ok(s) => s,
        Err(e) => {
            p.state.lock().ns.close();
            return Err(e);
        }
    };
    let h = hook();
    if let Some(h) = h {
        h.spawned(parent.client(), p.client());
    }
    if let Err(e) = start_thread(&p, &space, entry, stack, a0, a1) {
        p.state.lock().ns.close();
        if let Some(h) = h {
            h.exited(p.client());
        }
        return Err(e);
    }
    let h = parent.state.lock().insert(Handle::Process(p.clone()))?;
    Ok((h, p))
}

/// The child's address space with exe and mtos.dll mapped and its startup
/// info written: (space, entry, rdi, rsi).
fn build(caps: u32, bytes: &[u8], ns: &mut Namespace, startup: &Startup, std: [MtFid; 3]) -> Result<(Arc<AddressSpace>, usize, usize, usize), MtStatus> {
    let exe = image(bytes, MT_KIND_EXE)?;
    let dll = mtoskrnl_mm::mtdll().ok_or(MTOS_ERR_NOT_FOUND)?;
    if !startup.cwd.is_empty() {
        let _ = ns.set_cwd(&startup.cwd);
    }
    let space = AddressSpace::new()?;
    let exe_bias = bias(&exe, space.map_image(&exe)?);
    let dll_bias = bias(&dll, space.map_image(&dll)?);
    let info = startup::write(&space, startup, std, &ns.cwd(), caps)?;
    Ok((space, dll_bias.wrapping_add(dll.entry as usize), info, exe_bias))
}

/// MtCreateThread: a new thread of p running entry(arg) on a fresh
/// stack of stack_size bytes (0: STACK_SIZE).
pub fn create_thread(p: &Arc<Process>, entry: usize, arg: usize, stack_size: usize) -> Result<u64, MtStatus> {
    if p.exiting.load(Ordering::Acquire) {
        return Err(MTOS_ERR_CANCELLED);
    }
    let size = if stack_size == 0 { STACK_SIZE } else { stack_size };
    if size > STACK_MAX {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let space = p.state.lock().space()?;
    let stack = user_stack(&space, size)?;
    let t = match start_thread(p, &space, entry, stack, arg, 0) {
        Ok(t) => t,
        Err(e) => {
            let _ = space.unmap(stack.0, stack.1);
            return Err(e);
        }
    };
    p.state.lock().insert(Handle::Thread(t))
}

/// Waits until flag is set or timeout_ns passes.
fn wait_flag(flag: &AtomicU32, timeout_ns: u64) -> Result<(), MtStatus> {
    let c = cpu();
    let end = c.monotonic_ns().saturating_add(timeout_ns);
    while flag.load(Ordering::Acquire) == 0 {
        let left = if timeout_ns == MTOS_TIMEOUT_INFINITE { MTOS_TIMEOUT_INFINITE } else { end.saturating_sub(c.monotonic_ns()) };
        if left == 0 {
            return Err(MTOS_ERR_TIMEOUT);
        }
        let same = || flag.load(Ordering::Acquire) == 0;
        match ts::futex_wait(0, flag.as_ptr() as usize, MTOS_WAIT_PRIVATE, &same, left) {
            Ok(()) | Err(MTOS_ERR_TIMEOUT) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn set_flag(flag: &AtomicU32) {
    flag.store(1, Ordering::Release);
    let _ = ts::futex_wake(0, flag.as_ptr() as usize, MTOS_WAIT_PRIVATE, u32::MAX);
}

pub fn wait_process(p: &Process, timeout_ns: u64) -> Result<i32, MtStatus> {
    wait_flag(&p.done, timeout_ns)?;
    Ok(p.code.load(Ordering::Acquire))
}

pub fn wait_thread(t: &Thread, timeout_ns: u64) -> Result<i32, MtStatus> {
    wait_flag(&t.done, timeout_ns)?;
    Ok(t.code.load(Ordering::Acquire))
}

/// Ends p with code (unless it is already ending): every thread of it
/// exits at its next kernel boundary, the current one included.
pub fn kill(p: &Arc<Process>, code: i32) {
    if !p.exiting.swap(true, Ordering::AcqRel) {
        p.code.store(code, Ordering::Release);
    }
    let tids: Vec<Tid> = THREADS.lock().values().filter(|t| Arc::ptr_eq(&t.process, p)).map(|t| t.tid).collect();
    for tid in tids {
        ts::kill(tid);
    }
}

/// MtExitProcess: records code, kills every other thread of the process
/// and exits this one.
pub fn exit_process(code: i32) -> ! {
    let Some(t) = current() else {
        panic!("ps: exit_process outside a user thread");
    };
    kill(&t.process, code);
    drop(t);
    exit_thread(code)
}

/// Exits the current user thread if MtExitProcess killed it: called at
/// every kernel boundary (syscall return, interrupt from Ring 3).
pub fn exit_if_killed() {
    if !ts::killed() {
        return;
    }
    let code = current().map_or(0, |t| t.process.code.load(Ordering::Acquire));
    exit_thread(code)
}

/// MtExitThread: unmaps the thread's stack (its TLS lives at the top),
/// wakes its waiters and, for the last thread, tears the process down.
pub fn exit_thread(code: i32) -> ! {
    let Some(t) = current() else {
        panic!("ps: exit_thread outside a user thread");
    };
    let p = t.process.clone();
    // Off the user space before anyone can free it under us.
    ts::leave_user_space();
    if let Ok(space) = p.state.lock().space() {
        let _ = space.unmap(t.stack.0, t.stack.1);
    }
    t.code.store(code, Ordering::Release);
    set_flag(&t.done);
    THREADS.lock().remove(&t.tid);
    if p.live.fetch_sub(1, Ordering::AcqRel) == 1 {
        if !p.exiting.swap(true, Ordering::AcqRel) {
            p.code.store(code, Ordering::Release);
        }
        let (space, handles) = {
            let mut st = p.state.lock();
            st.ns.close();
            (st.space.take(), core::mem::take(&mut st.handles))
        };
        drop(handles);
        drop(space);
        if let Some(h) = hook() {
            h.exited(p.client());
        }
        set_flag(&p.done);
    }
    drop(p);
    drop(t);
    ts::exit()
}
