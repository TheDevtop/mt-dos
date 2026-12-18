# doskrnl-ex safety

## Why `unsafe`

The kernel entry receives a raw `BootInfo` from the bootloader, and the
Slice 2 stub calls HAL initialisation and page-table helpers.

## Where

`src/main.rs` (entry) and `src/stub.rs` (HAL smoke checks).

## Invariants

- `BootInfo` is checked (`abi_version`, `struct_size`) before use; its
  memory map pointer is an HHDM pointer to `mem_map_len` regions.
- `hal::init` runs once, first, with interrupts off.
- The paging check maps only an unused address in the MMIO window to a
  kernel page the stub owns, using page-table pages from its own zeroed bss.
