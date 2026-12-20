# mtoskrnl-hal-core safety

## Why `unsafe`

The HAL traits describe operations whose misuse breaks memory or interrupt
safety: IRQL changes, page tables, address-space and stack switches,
thread pointers, port I/O and MMIO mapping. `SpinLock` hands out `&mut T`
from a shared static.

## Where

- `lib.rs`: `unsafe fn` declarations in `HalCpuCore` and `HalPlatform`,
  each with a `# Safety` section; `cpu()` dereferences the registered CPU.
- `lock.rs`: `SpinLock`'s `Sync` impl and guard dereferences.

## Invariants

- **IRQL:** `raise_irql`/`lower_irql` pair up in LIFO order on one CPU.
- **Registered CPU:** `set_cpu` only stores pointers made from a
  `&'static`, so `cpu()` may dereference whatever it loads.
- **Spinlocks:** at most one guard exists per lock; the lock runs at
  Dispatch or above, so its holder is never preempted and the guard drops
  on the CPU that took it, restoring the IRQL it found.
- **Aliasing and lifetime:** `switch_address_space` only takes roots that
  map the kernel half; `switch_stack` resumes only stacks saved by an
  earlier switch or laid out by `init_stack`.
- **User memory:** `copy_from_user`/`copy_to_user` are safe to call because
  implementations must bound the range to the lower half (`user_range_ok`)
  and turn faults into `MTOS_ERR_ACCESS`.
- **MMIO:** `map_mmio` callers own the device range and never map it twice
  with different attributes.
