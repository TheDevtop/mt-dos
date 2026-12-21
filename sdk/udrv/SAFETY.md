# sdk-udrv safety

* Why: a Ring 3 driver reaches its device through memory: registers
  `MtMapDevice` maps and blocks `MtAllocDma` gives. `sdk-udrv` holds every
  access to them so a `udrv-*.exe` can be `#![forbid(unsafe_code)]`.
* Where: `src/hw.rs` only: the `mtos.dll` imports, `Mmio` and `Dma`
  (volatile register and descriptor accesses, byte copies, unmapping on
  drop).
* Invariants:
  * `Mmio` and `Dma` own their mapping, made by the kernel in this
    process, and unmap it exactly once, on drop. Every access is checked
    against the window or block before the pointer is formed, and register
    accesses are aligned to their width.
  * Register accesses are volatile, one per call, at the width asked for.
  * `Dma`'s byte copies are plain: a driver copies only while the device
    does not own the block, and calls `sync_to_device`/`sync_from_device`
    around each hand-over (the Pi's PCIe and SD DMA do not snoop the
    caches); the kernel refuses a sync outside the caller's DMA views.
  * Without an IOMMU (32A) the kernel cannot stop a device: a driver must
    stop its device before a `Dma` it gave the device is dropped.
