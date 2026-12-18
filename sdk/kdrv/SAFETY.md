# sdk-kdrv safety

The FFI shim between `base-kabi` and a driver's `Server`.

- **HostApi:** `entry` stores the kernel's `HostApi` pointer before
  anything else runs; the kernel keeps it valid while the driver is
  loaded, so `Host` holds it as `&'static`. Its calls may come from any
  thread, hence `Host: Send + Sync`.
- **Kernel pointers:** MMIO and DMA addresses handed back to the kernel
  are checked against its records, so the safe `Host` methods cannot
  free what the driver does not own. Using those addresses is the
  driver's own `unsafe`.
- **drv_ctx:** a `Box<Lock<D>>` made by `entry`. Every vtable call gets
  it back; `on_unload` frees it only on success, after which the kernel
  never enters the driver again. A failed or forced unload leaves it to
  the kernel's pool audit.
- **Lock:** `Lock::lock` is the only way to the driver and to the
  pending-reply table; `Guard` releases it on drop, so the `&mut` it
  hands out is unique. Nothing yields while holding one.
- **Requests:** `on_msg`'s and `entry`'s byte slices are read only for
  the call's duration; a zero-length cfg is never turned into a slice.
- **IRQs:** `register_irq` hands the kernel the driver's `fn() -> bool`
  as `drv_ctx`; `isr_tramp` turns it back into that type and nothing
  else. The isr runs at Device and must touch only lock-free state; the
  DPC only calls `wake`.
- **Allocator:** `Pool` passes size and alignment to the kernel's pool
  unchanged and returns null before `entry` has run.
