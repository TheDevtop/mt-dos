# dos-kdrv-abi safety

## Why `unsafe`

The crate defines the `#[repr(C)]` boundary between the kernel and Ring 0
drivers. Its types carry raw pointers (`*mut c_void` contexts, out-pointers,
`ByteSlice`) because both sides are separately compiled ELF images that only
share this layout.

## Where

Nowhere yet: the crate only declares types. Dereferencing the pointers is the
job of `dos-kdrv-loader` (kernel side) and `dos-kdrv-sdk` (driver side), each
under its own `SAFETY.md`.

## Invariants the users must keep

- **Layout:** fields are never reordered or removed in v1; additions need a new
  `KDRV_ABI_VERSION`.
- **Lifetime:** `ByteSlice` points at memory valid only for the duration of the
  call it is passed to. `HostApi` outlives the driver; `drv_ctx` lives until
  `on_unload` returns `DOS_OK`.
- **IRQL:** callbacks run at the levels in the crate docs; an isr or dpc must
  not call into pageable memory or block.
- **DMA/MMIO teardown:** everything obtained through `map_mmio` and `alloc_dma`
  is released through `unmap_mmio` and `dealloc_dma` before `on_unload`
  returns; the loader audits this per `DriverId`.
