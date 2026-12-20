# mtoskrnl-ex safety

## Why `unsafe`

The kernel entry receives a raw `BootInfo` from the bootloader, and the
stub calls HAL initialisation, page-table helpers, the memory core's init
and MMIO mapping, and enables interrupts.

## Where

`src/main.rs` (entry) and `src/stub.rs` (HAL smoke checks).

## Invariants

- `BootInfo` is checked (`abi_version`, `struct_size`) before use; its
  memory map pointer is an HHDM pointer to `mem_map_len` regions.
- `hal::init` runs once, first, with interrupts off.
- `vm::init` runs once, while only the trampoline lives in the lower half;
  interrupts are enabled only after the IRQ handler, LAPIC timer and
  scheduler are up.
- The MMIO check maps only the IOAPIC the MADT names, and only reads its
  version register.
- The user-process check reads its Ring 3 test code between two symbols
  the stub's own `global_asm!` places in `.rodata`.
- The paging check maps only an unused address in the MMIO window to a
  kernel page the stub owns, using page-table pages from its own zeroed bss.
