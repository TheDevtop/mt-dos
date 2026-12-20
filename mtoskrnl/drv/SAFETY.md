# mtoskrnl-drv safety

## Why `unsafe`

Loading a Ring 0 driver means writing an image into raw frames, mapping
it executable and calling into it through a function pointer; the
drivers call back through `extern "C"` functions taking raw pointers.

## Where

- `image.rs`: writing and reading the image's frames through the HHDM
  before they are mapped, and `map_sys`/`unmap_sys` of its pages.
- `lib.rs`: turning `entry_offset` into the entry function, and reading
  the vtable the entry filled in.
- `host.rs`: the `HostApi` functions: `host_ctx` back to its `Driver`,
  driver-supplied slices and out pointers, pool blocks, MMIO mappings and
  port I/O; `release`, freeing what a dead driver left.

## Invariants

- **W^X:** an image is complete (copied, relocated) before any page is
  mapped, each with its segment's protection; relocations may only
  target writable segments. The pages around it stay unmapped.
- **Lifetime:** `host_ctx` is the address of the `Driver` inside an
  `Arc` that the registry or an endpoint keeps; driver code runs only
  inside `Driver::call` (or the entry), which counts it. Unload marks the
  driver dead, waits for the count to drain, and only then frees what it
  held and unmaps it.
- **Resources:** every pool block, MMIO mapping and DMA buffer a driver
  gets is recorded; frees must match a record. Leaked pool and MMIO are
  taken back at unload; leaked DMA keeps the image mapped for good, since
  a device may still write there.
- **Interrupts:** `irq.rs` raises the IRQL around a driver's isr and
  lowers it to the value it returned. An isr or dpc runs only through
  `Driver::enter`, like every other call, and unload masks a driver's IRQs
  and frees their slots (step 3) before it marks the driver dead and waits
  for the calls inside it to end.
- **Ports:** port I/O only for ports on the driver's load-time allowlist.
- **Trust:** Ring 0 drivers can do anything; these checks catch mistakes,
  not malice.
