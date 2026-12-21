# mtoskrnl-hal-cpu-aarch64 safety

## Why `unsafe`

System registers (TTBRs, TCR, SCTLR, VBAR, DAIF, timer and ID registers),
cache and TLB maintenance, `ldtrb`/`sttrb`, assembly entry stubs, GIC
MMIO and translation-table writes through the HHDM cannot be expressed in
safe Rust.

## Where

- `cpu.rs`: register accessors, cache and TLB maintenance, the
  stack-switch and EL0-entry stubs, the `HalCpuCore` impl.
- `trap.rs`: the vector table, the overflow stack, `init`.
- `gic.rs`: GICv2 registers through a mapping `mtoskrnl-hal` makes and
  keeps; the virtual timer and counter; IRQs masked while the IRQL and
  `GICC_PMR` change together.
- `user.rs`: the user copy routines, PAN, fault fixup.
- `paging.rs`: translation-table reads and writes through the HHDM; TCR
  and TTBR0 at init.
- `psci.rs`: `smc`/`hvc` into the firmware.
- `usertest.rs`: the symbols bracketing the user-mode self-test's code.

## Invariants

- **Init order:** `init` runs once on the boot CPU with interrupts masked;
  `gic_init` and `init_timer` follow, still masked, before
  `enable_interrupts`.
- **User copies:** ranges are checked against `USER_VA_END` first; user
  memory is reached only by `ldtrb`/`sttrb`, which are checked as EL0
  accesses, so a kernel page is never reachable through them. Only those
  two instructions are fixed up after a data abort. PAN, where present,
  stays on, and every exception to EL1 sets it (`SCTLR_EL1.SPAN` clear).
- **Vectors:** each saves the whole register file, `SP_EL0`, `ELR`, `SPSR`,
  `ESR` and `FAR` before any Rust runs. Kernel vectors refuse to push a
  frame into a kernel stack's guard and report that from a static overflow
  stack instead; `TPIDR_EL1` is scratch there and nowhere else.
- **Syscalls:** IRQs are unmasked only around the handler, masked again
  before the frame is restored.
- **EL0 entry:** `enter_user` masks DAIF, sets the kernel stack top it
  was given, builds `SPSR = EL0t` with DAIF clear and clears every other
  register, so no kernel value leaks to user mode. Callers pass lower-half
  `entry`/`stack` only. Exceptions from EL0 land on that stack top, since
  every return to EL0 has unwound the stack to it.
- **Translation:** TTBR1 holds the kernel half; TTBR0 is 47 bits
  (`T0SZ = 17`) and holds only user tables, all ASID 0: user leaves are
  non-global and a switch drops ASID 0's entries. Kernel leaves are UXN,
  user leaves PXN. New entries are published with `dsb ishst; isb`;
  executable pages get their HHDM alias cleaned to the point of
  unification and the instruction cache invalidated before mapping
  returns.
- **IRQL:** each CPU's `Irql` is mirrored in `GICC_PMR` once the GIC is up;
  a raise reads the mask back, and an interrupt signalled late reads as
  spurious from `GICC_IAR`. Timer and dispatch share one priority, below
  devices.
- **Interrupts:** the IRQ path rearms the (level) timer and EOIs before
  calling the handler, which may switch threads.
- **Thread switch:** `mtos_switch_stack` saves DAIF with the callee-saved
  registers, so each thread resumes with its own mask. `init_stack` writes
  a frame that only `mtos_switch_stack` consumes, below a 16-byte-aligned
  top.
- **PSCI:** only `SYSTEM_OFF` and `SYSTEM_RESET`, which take no arguments
  and touch no kernel memory; the call clobbers what SMCCC allows.
- **DMA:** cache maintenance works on whole lines covering the range;
  callers keep DMA buffers line-aligned.
