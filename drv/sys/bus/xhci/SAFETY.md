# sys-xhci safety

## Why `unsafe`

The controller is driven through memory: its registers (MMIO) and DMA
pages holding the device context array, scratchpads, the command and
event rings, each device's input context and transfer rings, interrupt
IN buffers and the transfer bounce buffer. Plus what `export_kdrv!`
expands to.

## Where

`xhci.rs`: `rd`/`wr`/`put` (volatile accesses), ring and context
writes, event reads, and copies to and from the bounce and interrupt
buffers. `lib.rs`: only `export_kdrv!(Usb0)`. `usb.rs` has none.

## Invariants

- The MMIO mapping is sized from the capability registers to cover the
  operational registers through the last port, interrupter 0 and the
  doorbells of every enabled slot; every register offset is below it.
- Every DMA access is inside a block `Xhci` allocated itself, at an
  offset bounded by its fixed layout: a ring page's 256 TRBs, a context
  page's 33 contexts of at most 64 bytes, the DCBAA's `slots + 1`
  entries, `CHUNK` bytes of bounce buffer, a page of interrupt buffer.
- DMA memory is cleaned after the CPU writes it and invalidated before
  the CPU reads what the controller wrote: the Pi's PCIe does not snoop
  the caches. Allocation zeroes a block (the kernel's DMA pages may hold
  a previous owner's TRBs) and cleans it at once, so no dirty line can
  later overwrite what the controller put there.
- A TRB's cycle bit is written last; the doorbell follows a full fence.
- One transfer at a time (under the sdk's lock) on the bounce buffer;
  an interrupt IN transfer owns its endpoint's buffer until its event.
  A transfer that fails or times out has its endpoint stopped or reset
  and its dequeue pointer moved past it before the buffer is reused; if
  that command times out the controller is marked broken and nothing
  is queued again.
- `Drop` halts the controller before freeing its DMA; if it will not
  halt the DMA is kept and the kernel reports the driver as leaked.
