# dos-boot-efi safety

## Why `unsafe`

The loader calls UEFI through raw function-pointer tables, writes the pages
it allocates, builds page tables, and switches CPU state to enter the kernel.

## Where

- `main.rs`: system/boot-services access, `Pages` slices, GOP and DTB
  reads, the final `BootInfo` store.
- `fs.rs`: file-protocol calls.
- `memmap.rs`: reading descriptors at `desc_size` stride.
- `handoff.rs`: page-table entry reads and writes in the pool.
- `arch/*.rs`: serial I/O, the `mtdos_enter` trampoline, cache cleaning.

## Invariants

- **Lifetime:** all loader memory comes from `AllocatePages(LoaderData)`, is
  zeroed on allocation and never freed, so the `'static` slices stay valid
  until the kernel takes over. Firmware pointers are used only while boot
  services run.
- **Boot services:** nothing calls UEFI after `ExitBootServices` succeeds;
  nothing prints or allocates between the final `GetMemoryMap` and it.
- **Aliasing:** `Pages::slice_mut` needs `&mut Pages`; page-table pool pages
  are handed out once each.
- **Mappings:** kernel segments are mapped R, RX or RW per their flags, never
  RWX; RAM goes only into the HHDM, MMIO only into the separate window.
- **Hand-off:** interrupts masked, DF clear, NXE and WP set (amd64); the
  trampoline sits in one page that the new tables identity-map; aarch64
  cleans everything the kernel reads to the point of coherency first.
- **ABI:** the amd64 trampoline is declared `sysv64` because the UEFI
  target's default C ABI is Microsoft x64.
