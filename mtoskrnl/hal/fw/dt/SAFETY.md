# mtoskrnl-hal-fw-dt safety

## Why `unsafe`

The DTB is physical memory the kernel reaches through the HHDM.

## Where

Only `from_hhdm`. Parsing is `base_rtl::fdt`, which forbids `unsafe`.

## Invariants

- The caller guarantees the whole blob (`totalsize` bytes) is mapped at
  `hhdm + phys` and stays unmodified while the returned `Fdt` is used.
- Read-only; no IRQL, DMA or MMIO concerns.
