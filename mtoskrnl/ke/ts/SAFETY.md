# mtoskrnl-ke-ts safety

## Why `unsafe`

Switching threads hands the CPU to another kernel stack, the syscall
hook dereferences a registered handler, and `Mutex` hands out `&mut T`
from a shared value.

## Where

- `lib.rs`: `switch`, `thread_main`, `at_dispatch`, `exit`, `Sched::add`
  (`init_stack`) and `syscall`.
- `mutex.rs`: `Mutex`'s `Sync` impl and guard dereferences.

## Invariants

- **Switching:** threads switch only at Dispatch with no spinlock held. The
  scheduler lock is dropped before the switch; nothing else can touch the
  run queues meanwhile because this CPU cannot be preempted at Dispatch.
  (SMP will need a per-thread "still switching out" flag.)
- **Saved stack pointers:** `reschedule` returns a pointer into a boxed
  thread that stays alive until `reap`, which runs only after the switch
  away from it has completed.
- **IRQL:** each thread restores its own saved IRQL when it resumes; a new
  thread starts at Dispatch and drops to Passive in `thread_main`; an
  exiting thread never lowers.
- **Mutex:** at most one guard exists at a time: the state word goes from
  unlocked to locked only by compare-and-swap or swap, and only the guard
  sets it back.
- **Syscall hook:** `set_syscall_handler` only stores pointers made from a
  `&'static`.
