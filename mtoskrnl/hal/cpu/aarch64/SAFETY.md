# mtoskrnl-hal-cpu-aarch64 safety

## Why `unsafe`

System-register access (`CurrentEL`, `TPIDR_EL0`) and TLB maintenance need
inline assembly.

## Where

Only `src/lib.rs`, inside `#[cfg(target_arch = "aarch64")]`.

## Invariants

- `set_user_tp` is only called for the thread running on this CPU.
- TLB invalidation is bracketed by `dsb`/`isb` and never makes a mapping
  more permissive.
- No DMA, MMIO or IRQL handling yet (M2).
