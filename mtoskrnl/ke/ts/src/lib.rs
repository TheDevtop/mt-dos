// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Executive core: round-robin scheduler over per-CPU run queues, DPCs,
//! private futexes (18A), per-thread completion rings (17A) and the
//! syscall hook.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

mod mutex;
mod ring;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use base_abi::{
    MTOS_ERR_CANCELLED, MTOS_ERR_INVALID_ARG, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MTOS_ERR_WOULD_BLOCK, MTOS_OK, MTOS_TIMEOUT_INFINITE,
    MTOS_WAIT_PRIVATE, MTOS_WAIT_SHARED, MtCompletion, MtStatus,
};
use mtoskrnl_hal_core::{CpuId, Irql, MAX_CPUS, PhysAddr, SpinLock, VirtAddr, cpu, user_range_ok};
use mtoskrnl_ke_vm::{KStack, alloc_stack, kernel_root};

pub use mutex::{Mutex, MutexGuard};
pub use ring::{RING_SLOTS, Ring};

pub type Tid = u64;

const NEVER: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Running,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    None,
    Sleep,
    Futex(u64, usize),
    Ring,
}

struct Thread {
    sp: usize,
    // Owned so it is freed with the thread; None for the boot thread,
    // which runs on the boot stack.
    _stack: Option<KStack>,
    state: State,
    wait: Wait,
    deadline: u64,
    // Why the last wait ended.
    status: MtStatus,
    cpu: usize,
    entry: fn(usize),
    arg: usize,
    ring: Ring,
    // Sleeping-lock ranks this thread holds (debug builds).
    held: [u64; 4],
    // Address space: the kernel root, or the user space it runs in.
    root: PhysAddr,
    // User thread pointer, reloaded whenever the thread runs.
    tp: usize,
    // Ring 3 start: entry, stack, first two arguments.
    user: Option<[usize; 4]>,
    // Exit at the next kernel boundary; waits fail with MTOS_ERR_CANCELLED.
    killed: bool,
}

struct Cpu {
    id: CpuId,
    run: VecDeque<Tid>,
    current: Tid,
    idle: Tid,
    // A thread that exited on this CPU, freed by whoever runs next.
    dead: Option<Box<Thread>>,
    // The address space loaded on this CPU.
    root: PhysAddr,
}

struct Sched {
    threads: BTreeMap<Tid, Box<Thread>>,
    cpus: Vec<Cpu>,
    futex: BTreeMap<(u64, usize), VecDeque<Tid>>,
    sleepers: BTreeSet<(u64, Tid)>,
    next: Tid,
}

// Rank 50 (mtoskrnl-design.md §4.1): run queues and futex buckets share one
// lock in M1.
static SCHED: SpinLock<Sched> = SpinLock::new(
    50,
    Irql::Dispatch,
    Sched { threads: BTreeMap::new(), cpus: Vec::new(), futex: BTreeMap::new(), sleepers: BTreeSet::new(), next: 0 },
);

const NDPC: usize = 64;

struct Dpcs {
    q: [(fn(usize), usize); NDPC],
    head: usize,
    len: usize,
}

fn nop(_: usize) {}

// Device level: ISRs queue DPCs, and ISRs cannot allocate.
static DPCS: [SpinLock<Dpcs>; MAX_CPUS] =
    [const { SpinLock::new(90, Irql::Device, Dpcs { q: [(nop as fn(usize), 0); NDPC], head: 0, len: 0 }) }; MAX_CPUS];

static STARTED: AtomicBool = AtomicBool::new(false);

/// True once init has made the running context a thread.
fn started() -> bool {
    STARTED.load(Ordering::Acquire)
}

fn this_cpu(s: &Sched) -> usize {
    let id = cpu().current_cpu_id();
    s.cpus.iter().position(|c| c.id == id).expect("ts: cpu not started")
}

impl Sched {
    fn thread(&mut self, tid: Tid) -> &mut Thread {
        self.threads.get_mut(&tid).expect("ts: no such thread")
    }

    fn add(&mut self, stack: Option<KStack>, root: PhysAddr, entry: fn(usize), arg: usize, cpu_index: usize, state: State) -> Tid {
        self.next += 1;
        let tid = self.next;
        let sp = match &stack {
            // SAFETY: k is a fresh kernel stack nobody runs on.
            Some(k) => unsafe { cpu().init_stack(k.top(), thread_main, tid as usize) },
            None => 0,
        };
        let t = Thread {
            sp,
            _stack: stack,
            state,
            wait: Wait::None,
            deadline: NEVER,
            status: MTOS_OK,
            cpu: cpu_index,
            entry,
            arg,
            ring: Ring::new(),
            held: [0; 4],
            root,
            tp: 0,
            user: None,
            killed: false,
        };
        self.threads.insert(tid, Box::new(t));
        tid
    }

    fn wake(&mut self, tid: Tid, status: MtStatus) {
        let Some(t) = self.threads.get_mut(&tid) else {
            return;
        };
        if t.state != State::Blocked {
            return;
        }
        let (wait, deadline, c) = (t.wait, t.deadline, t.cpu);
        t.state = State::Ready;
        t.wait = Wait::None;
        t.deadline = NEVER;
        t.status = status;
        if let Wait::Futex(space, va) = wait {
            if let Some(q) = self.futex.get_mut(&(space, va)) {
                q.retain(|&w| w != tid);
                if q.is_empty() {
                    self.futex.remove(&(space, va));
                }
            }
        }
        if deadline != NEVER {
            self.sleepers.remove(&(deadline, tid));
        }
        self.cpus[c].run.push_back(tid);
    }

    fn expire(&mut self, now: u64) {
        while let Some(&(d, tid)) = self.sleepers.first() {
            if d > now {
                break;
            }
            let status = if self.thread(tid).wait == Wait::Sleep { MTOS_OK } else { MTOS_ERR_TIMEOUT };
            self.wake(tid, status);
        }
    }

    /// Picks the next thread for this CPU. Returns (where to save the
    /// running thread's stack pointer, the stack pointer to resume), or
    /// None to keep running.
    fn reschedule(&mut self, how: How) -> Option<(*mut usize, usize)> {
        let c = this_cpu(self);
        let (prev, idle) = (self.cpus[c].current, self.cpus[c].idle);
        match how {
            // The idle thread is never queued: it runs when nothing else can.
            How::Yield if prev != idle => {
                if self.cpus[c].run.is_empty() {
                    return None;
                }
                self.thread(prev).state = State::Ready;
                self.cpus[c].run.push_back(prev);
            }
            How::Yield | How::Block => {}
            How::Exit => {
                let t = self.threads.remove(&prev).expect("ts: no current thread");
                self.cpus[c].dead = Some(t);
            }
        }
        let next = self.cpus[c].run.pop_front().unwrap_or(idle);
        if next == prev {
            self.thread(prev).state = State::Running;
            return None;
        }
        self.cpus[c].current = next;
        let n = self.thread(next);
        n.state = State::Running;
        let (nsp, root, tp) = (n.sp, n.root, n.tp);
        let kstack = n._stack.as_ref().map(KStack::top);
        let h = cpu();
        if let Some(top) = kstack {
            h.set_kernel_stack(top);
        }
        // SAFETY: tp belongs to the thread about to run here.
        unsafe { h.set_user_tp(tp) };
        if self.cpus[c].root != root {
            // SAFETY: every root shares the kernel half, where this code
            // and all kernel stacks live.
            unsafe { h.switch_address_space(root) };
            self.cpus[c].root = root;
        }
        let psp: *mut usize = match how {
            How::Exit => &mut self.cpus[c].dead.as_mut().expect("ts: lost dead thread").sp,
            _ => &mut self.thread(prev).sp,
        };
        Some((psp, nsp))
    }

    /// Puts the current thread to sleep and picks another. The caller has
    /// already put it on whatever list will wake it.
    fn block(&mut self, wait: Wait, deadline: u64) -> Option<(*mut usize, usize)> {
        let c = this_cpu(self);
        let tid = self.cpus[c].current;
        let t = self.thread(tid);
        // A killed thread must reach its kernel boundary, not sleep.
        if t.killed {
            t.status = MTOS_ERR_CANCELLED;
            if let Wait::Futex(space, va) = wait {
                if let Some(q) = self.futex.get_mut(&(space, va)) {
                    q.retain(|&w| w != tid);
                }
            }
            return None;
        }
        t.state = State::Blocked;
        t.wait = wait;
        t.deadline = deadline;
        t.status = MTOS_OK;
        if deadline != NEVER {
            self.sleepers.insert((deadline, tid));
        }
        self.reschedule(How::Block)
    }

    fn current(&self) -> Tid {
        self.cpus[this_cpu(self)].current
    }
}

#[derive(Clone, Copy)]
enum How {
    Yield,
    Block,
    Exit,
}

/// Switches to the thread reschedule picked, and frees whatever exited.
///
/// # Safety
/// At Irql::Dispatch with no spinlock held; p comes from reschedule or
/// block on this CPU.
unsafe fn switch(p: Option<(*mut usize, usize)>) {
    let Some((prev, next)) = p else {
        return;
    };
    // SAFETY: prev points into a thread the scheduler keeps alive until
    // reaped, next is a saved or fresh stack pointer (caller).
    unsafe { cpu().switch_stack(prev, next) };
    reap();
}

fn reap() {
    let dead = {
        let mut s = SCHED.lock();
        let c = this_cpu(&s);
        s.cpus[c].dead.take()
    };
    drop(dead);
}

/// Runs f at Dispatch, where this CPU cannot be preempted.
fn at_dispatch<R>(f: impl FnOnce() -> R) -> R {
    let c = cpu();
    assert!(c.current_irql() < Irql::Dispatch, "ts: wait at dispatch level");
    // SAFETY: lowered again below on this CPU; a thread switched away in f
    // comes back here on its own stack.
    let old = unsafe { c.raise_irql(Irql::Dispatch) };
    let r = f();
    // SAFETY: pairs with the raise above.
    unsafe { c.lower_irql(old) };
    r
}

fn deadline(timeout_ns: u64) -> u64 {
    if timeout_ns == MTOS_TIMEOUT_INFINITE {
        return NEVER;
    }
    cpu().monotonic_ns().saturating_add(timeout_ns).min(NEVER - 1)
}

extern "C" fn thread_main(tid: usize) -> ! {
    reap();
    let (entry, arg, user) = {
        let mut s = SCHED.lock();
        let t = s.thread(tid as Tid);
        (t.entry, t.arg, t.user)
    };
    // SAFETY: switch_stack started this thread at Dispatch; it runs at
    // Passive and nothing on its fresh stack expects anything else.
    unsafe { cpu().lower_irql(Irql::Passive) };
    if let Some([pc, sp, a0, a1]) = user {
        // SAFETY: reschedule loaded this thread's user space and kernel
        // stack; spawn_user checked pc and sp lie in the user half.
        unsafe { cpu().enter_user(pc, sp, a0, a1) };
    }
    entry(arg);
    exit()
}

fn idle(_: usize) {
    loop {
        yield_now();
        cpu().halt();
    }
}

/// Makes the running boot context this CPU's first thread and gives the
/// CPU an idle thread. The heap must be up.
pub fn init() -> Result<(), MtStatus> {
    let stack = alloc_stack()?;
    let mut s = SCHED.lock();
    let c = s.cpus.len();
    let root = kernel_root();
    let boot = s.add(None, root, nop, 0, c, State::Running);
    let idle = s.add(Some(stack), root, idle, 0, c, State::Ready);
    s.cpus.push(Cpu { id: cpu().current_cpu_id(), run: VecDeque::new(), current: boot, idle, dead: None, root });
    STARTED.store(true, Ordering::Release);
    Ok(())
}

/// Starts a kernel thread running entry(arg) at Passive.
pub fn spawn(entry: fn(usize), arg: usize) -> Result<Tid, MtStatus> {
    let stack = alloc_stack()?;
    let mut s = SCHED.lock();
    let c = this_cpu(&s);
    let tid = s.add(Some(stack), kernel_root(), entry, arg, c, State::Ready);
    s.cpus[c].run.push_back(tid);
    Ok(tid)
}

/// Starts a thread in the user space root at entry with stack pointer
/// stack and arguments a0, a1.
pub fn spawn_user(root: PhysAddr, entry: usize, stack: usize, a0: usize, a1: usize) -> Result<Tid, MtStatus> {
    if !user_range_ok(VirtAddr(entry), 1) || !user_range_ok(VirtAddr(stack), 0) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let kstack = alloc_stack()?;
    let mut s = SCHED.lock();
    let c = this_cpu(&s);
    let tid = s.add(Some(kstack), root, nop, 0, c, State::Ready);
    s.thread(tid).user = Some([entry, stack, a0, a1]);
    s.cpus[c].run.push_back(tid);
    Ok(tid)
}

/// Moves the current thread onto the kernel root, so its user space can
/// be freed under it.
pub fn leave_user_space() {
    let root = kernel_root();
    let mut s = SCHED.lock();
    let c = this_cpu(&s);
    let tid = s.cpus[c].current;
    s.thread(tid).root = root;
    if s.cpus[c].root != root {
        // SAFETY: the kernel root maps the kernel half and never goes away.
        unsafe { cpu().switch_address_space(root) };
        s.cpus[c].root = root;
    }
}

/// Sets the current thread's user thread pointer (MtSetThreadPointer).
pub fn set_tp(tp: usize) {
    let mut s = SCHED.lock();
    let tid = s.current();
    s.thread(tid).tp = tp;
    // SAFETY: tp is for the user thread running here.
    unsafe { cpu().set_user_tp(tp) };
}

/// Marks tid to exit at its next kernel boundary and ends its wait.
pub fn kill(tid: Tid) {
    let mut s = SCHED.lock();
    let Some(t) = s.threads.get_mut(&tid) else {
        return;
    };
    t.killed = true;
    s.wake(tid, MTOS_ERR_CANCELLED);
}

pub fn killed() -> bool {
    let mut s = SCHED.lock();
    let tid = s.current();
    s.thread(tid).killed
}

/// Nanoseconds since clock calibration.
pub fn now() -> u64 {
    cpu().monotonic_ns()
}

pub fn current() -> Tid {
    SCHED.lock().current()
}

pub fn yield_now() {
    at_dispatch(|| {
        let p = SCHED.lock().reschedule(How::Yield);
        // SAFETY: at Dispatch, the scheduler lock released.
        unsafe { switch(p) }
    })
}

pub fn exit() -> ! {
    assert!(cpu().current_irql() < Irql::Dispatch, "ts: exit at dispatch level");
    // SAFETY: never lowered here: this thread does not run again, and the
    // next one restores its own IRQL.
    unsafe { cpu().raise_irql(Irql::Dispatch) };
    let p = SCHED.lock().reschedule(How::Exit);
    // SAFETY: at Dispatch, the scheduler lock released.
    unsafe { switch(p) };
    unreachable!("ts: exited thread resumed")
}

pub fn sleep(ns: u64) {
    let d = deadline(ns);
    at_dispatch(|| {
        let p = SCHED.lock().block(Wait::Sleep, d);
        // SAFETY: at Dispatch, the scheduler lock released.
        unsafe { switch(p) }
    })
}

/// Blocks while same() holds, until futex_wake on (space, va) or the
/// timeout. same() runs with the futex bucket locked, so a wake between it
/// and the sleep is not lost. Wakeups may be spurious: callers re-check.
pub fn futex_wait(space: u64, va: usize, flags: u32, same: &dyn Fn() -> bool, timeout_ns: u64) -> Result<(), MtStatus> {
    check_futex(va, flags)?;
    let d = deadline(timeout_ns);
    at_dispatch(|| {
        let (p, tid) = {
            let mut s = SCHED.lock();
            if !same() {
                return Ok(());
            }
            if timeout_ns == 0 {
                return Err(MTOS_ERR_TIMEOUT);
            }
            let tid = s.current();
            s.futex.entry((space, va)).or_default().push_back(tid);
            (s.block(Wait::Futex(space, va), d), tid)
        };
        // SAFETY: at Dispatch, the scheduler lock released.
        unsafe { switch(p) };
        match SCHED.lock().thread(tid).status {
            MTOS_OK => Ok(()),
            e => Err(e),
        }
    })
}

/// Wakes up to max waiters on (space, va); returns how many.
pub fn futex_wake(space: u64, va: usize, flags: u32, max: u32) -> Result<u32, MtStatus> {
    check_futex(va, flags)?;
    // Nobody can be waiting before the scheduler runs.
    if !started() {
        return Ok(0);
    }
    let mut s = SCHED.lock();
    let mut n = 0;
    while n < max {
        let Some(tid) = s.futex.get_mut(&(space, va)).and_then(|q| q.pop_front()) else {
            break;
        };
        s.wake(tid, MTOS_OK);
        n += 1;
    }
    Ok(n)
}

fn check_futex(va: usize, flags: u32) -> Result<(), MtStatus> {
    match flags {
        MTOS_WAIT_PRIVATE if va % 4 == 0 => Ok(()),
        MTOS_WAIT_PRIVATE => Err(MTOS_ERR_INVALID_ARG),
        MTOS_WAIT_SHARED => Err(MTOS_ERR_UNSUPPORTED),
        _ => Err(MTOS_ERR_INVALID_ARG),
    }
}

/// Reserves a completion slot on the current thread for one async request.
pub fn ring_reserve() -> Result<u16, MtStatus> {
    let mut s = SCHED.lock();
    let tid = s.current();
    s.thread(tid).ring.reserve()
}

/// Gives back a slot the current thread reserved but never submitted.
pub fn ring_cancel(tag: u16) {
    let mut s = SCHED.lock();
    let tid = s.current();
    s.thread(tid).ring.cancel(tag);
}

/// Posts a completion for a tag thread tid reserved, waking it if it waits.
pub fn ring_complete(tid: Tid, c: MtCompletion) -> Result<(), MtStatus> {
    let mut s = SCHED.lock();
    let t = s.threads.get_mut(&tid).ok_or(MTOS_ERR_INVALID_ARG)?;
    t.ring.complete(c)?;
    if t.wait == Wait::Ring {
        s.wake(tid, MTOS_OK);
    }
    Ok(())
}

/// Drains completions into out, waiting up to timeout_ns for the first.
pub fn wait_many(out: &mut [MtCompletion], timeout_ns: u64) -> Result<usize, MtStatus> {
    if out.is_empty() {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let d = deadline(timeout_ns);
    at_dispatch(|| {
        loop {
            let (p, tid) = {
                let mut s = SCHED.lock();
                let tid = s.current();
                let r = &mut s.thread(tid).ring;
                if !r.is_empty() {
                    return Ok(r.drain(out));
                }
                if timeout_ns == 0 {
                    return Err(MTOS_ERR_TIMEOUT);
                }
                (s.block(Wait::Ring, d), tid)
            };
            // SAFETY: at Dispatch, the scheduler lock released.
            unsafe { switch(p) };
            let st = SCHED.lock().thread(tid).status;
            if st != MTOS_OK {
                return Err(st);
            }
        }
    })
}

impl Dpcs {
    fn push(&mut self, f: fn(usize), arg: usize) -> Result<(), MtStatus> {
        if self.len == NDPC {
            return Err(MTOS_ERR_WOULD_BLOCK);
        }
        self.q[(self.head + self.len) % NDPC] = (f, arg);
        self.len += 1;
        Ok(())
    }

    fn pop(&mut self) -> Option<(fn(usize), usize)> {
        if self.len == 0 {
            return None;
        }
        let d = self.q[self.head];
        self.head = (self.head + 1) % NDPC;
        self.len -= 1;
        Some(d)
    }
}

/// Queues f(arg) to run at Dispatch on this CPU. Safe from any IRQL up to
/// Device.
pub fn queue_dpc(f: fn(usize), arg: usize) -> Result<(), MtStatus> {
    let c = cpu();
    DPCS[c.current_cpu_id().0 as usize].lock().push(f, arg)?;
    c.request_dispatch();
    Ok(())
}

fn run_dpcs() {
    let q = &DPCS[cpu().current_cpu_id().0 as usize];
    loop {
        let Some((f, arg)) = q.lock().pop() else {
            break;
        };
        f(arg);
    }
}

fn tick(preempt: bool) {
    at_dispatch(|| {
        run_dpcs();
        let p = {
            let mut s = SCHED.lock();
            s.expire(cpu().monotonic_ns());
            let c = this_cpu(&s);
            if preempt || s.cpus[c].current == s.cpus[c].idle { s.reschedule(How::Yield) } else { None }
        };
        // SAFETY: at Dispatch, the scheduler lock released.
        unsafe { switch(p) }
    })
}

/// The HZ timer interrupt: runs DPCs, wakes expired waits, and preempts.
pub fn clock() {
    tick(true);
}

/// The dispatch interrupt queue_dpc asks for: runs DPCs, and leaves the
/// idle thread if they made work.
pub fn dispatch() {
    tick(false);
}

/// Carries trapped Mt* calls up to mtoskrnl-ex without ke -> ps/ns/msg edges.
pub trait SyscallHandler: Sync {
    fn syscall(&self, nr: u32, args: [u64; 6]) -> MtStatus;
}

static SYSCALL: AtomicPtr<&'static dyn SyscallHandler> = AtomicPtr::new(ptr::null_mut());

pub fn set_syscall_handler(h: &'static &'static dyn SyscallHandler) {
    SYSCALL.store(ptr::from_ref(h).cast_mut(), Ordering::Release);
}

pub fn syscall(nr: u32, args: [u64; 6]) -> MtStatus {
    let p = SYSCALL.load(Ordering::Acquire);
    if p.is_null() {
        return MTOS_ERR_UNSUPPORTED;
    }
    // SAFETY: SYSCALL only ever holds a pointer made from a &'static by
    // set_syscall_handler.
    unsafe { (*p).syscall(nr, args) }
}
