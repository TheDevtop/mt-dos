# doskrnl-hal-cpu-amd64 safety

## Why `unsafe`

Privileged instructions (CR0/3/4/8, MSRs, `lgdt`/`lidt`/`ltr`, `in`/`out`,
`invlpg`, `rdrand`, `stac`/`clac`), assembly entry stubs and page-table
writes through the HHDM cannot be expressed in safe Rust.

## Where

- `cpu.rs`: register and port accessors; the `HalCpuCore` impl.
- `trap.rs`: GDT/TSS/IDT statics, exception stubs, `init`.
- `user.rs`: the `mtdos_copy_user` routine, SMAP bracketing, fault fixup.
- `syscall.rs`: SYSCALL MSRs, the GS-relative entry stub.
- `paging.rs`: page-table reads and writes through the HHDM.

## Invariants

- **Init order:** `init` runs once on the boot CPU with interrupts off,
  before anything reads the descriptor-table statics; afterwards they are
  only read by the CPU.
- **User copies:** ranges are checked against `USER_VA_END` first; AC is
  saved and restored so nested callers keep their SMAP state; the only
  instruction allowed to fault on user memory is `mtdos_copy_user_insn`,
  and the page-fault path redirects exactly that RIP to the fixup.
- **Syscall entry:** runs with IF, TF, DF and AC cleared (FMASK); swaps to
  the kernel stack set by `set_kernel_stack` before touching memory; refuses
  to SYSRET to a non-canonical RIP.
- **IRQL:** CR8 holds the class mask for the current `Irql`; callers pair
  raise and lower.
- **Paging:** callers guarantee the root is a live hierarchy mapped in the
  HHDM and that new mappings do not alias kernel memory with conflicting
  attributes.
- **DMA/MMIO:** amd64 is cache-coherent; cache maintenance calls are no-ops.
