# mtoskrnl-hal-cpu-amd64 safety

## Why `unsafe`

Privileged instructions (CR0/3/4/8, MSRs, `lgdt`/`lidt`/`ltr`, `in`/`out`,
`invlpg`, `rdrand`, `stac`/`clac`), assembly entry stubs and page-table
writes through the HHDM cannot be expressed in safe Rust.

## Where

- `cpu.rs`: register and port accessors; the stack-switch stub; the
  `HalCpuCore` impl.
- `trap.rs`: GDT/TSS/IDT statics, the 256 vector stubs, `init`.
- `apic.rs`: x2APIC and timer MSRs, PIC masking, PIT calibration.
- `ioapic.rs`: the IOAPIC's select/window registers, through a mapping
  `mtoskrnl-ex` makes and keeps; the pair is used only under its lock.
- `user.rs`: the `mtos_copy_user` routine, SMAP bracketing, fault fixup.
- `syscall.rs`: SYSCALL MSRs, the GS-relative entry stub.
- `paging.rs`: page-table reads and writes through the HHDM.
- `usertest.rs`: the symbols bracketing the user-mode self-test's code.

## Invariants

- **Init order:** `init` runs once on the boot CPU with interrupts off,
  before anything reads the descriptor-table statics; afterwards they are
  only read by the CPU.
- **User copies:** ranges are checked against `USER_VA_END` first; AC is
  saved and restored so nested callers keep their SMAP state; the only
  instruction allowed to fault on user memory is `mtos_copy_user_insn`,
  and the page-fault path redirects exactly that RIP to the fixup.
- **Syscall entry:** runs with IF, TF, DF and AC cleared (FMASK); swaps to
  the kernel stack set by `set_kernel_stack` before touching memory; enables
  interrupts only around the handler and disables them again before GS and
  the stack go back; refuses to SYSRET to a non-canonical RIP.
- **GS base:** kernel code always runs with the kernel GS base. Syscall
  entry and the trap stubs swap it in when coming from Ring 3 (and back out
  on return); `mtos_enter_user` swaps it out with interrupts off until
  `iretq`.
- **Ring 3 entry:** `enter_user` builds an `iretq` frame with the user
  selectors and IF set and clears every other register, so no kernel value
  leaks to user mode. Callers pass lower-half `entry`/`stack` only.
- **User tables:** user mappings set U on every level; `free_user` frees
  only lower-half table pages, which only `map_4k` created.
- **IRQL:** CR8 holds the class mask for the current `Irql`; callers pair
  raise and lower. The timer and dispatch vectors sit in class 2, so they
  stay pending in the LAPIC while the IRQL is Dispatch or above.
- **Interrupts:** the IRQ path EOIs before calling the handler, which may
  switch threads; the spurious vector is never EOI'd.
- **Thread switch:** `mtos_switch_stack` saves RFLAGS with the callee-saved
  registers, so each thread resumes with its own IF. `init_stack` writes a
  frame that only `mtos_switch_stack` consumes, below a 16-byte-aligned top.
- **Paging:** callers guarantee the root is a live hierarchy mapped in the
  HHDM and that new mappings do not alias kernel memory with conflicting
  attributes.
- **DMA/MMIO:** amd64 is cache-coherent; cache maintenance calls are no-ops.
