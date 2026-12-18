# sys-virtio-blk safety

## Why `unsafe`

The device is driven through memory: its PCI capability regions (MMIO)
and a DMA block holding the virtqueue, the request header, its status
byte and the data bounce buffer. Plus what `export_kdrv!` expands to.

## Where

`virtio.rs`: `rd`/`wr` (volatile accesses), zeroing the DMA block, and
the bounce-buffer slice. `lib.rs`: only `export_kdrv!(Blk0)`.

## Invariants

- Every `rd`/`wr` is inside a region `Blk::open` mapped or allocated
  itself, at an offset checked against its length: the common config
  (at least 0x38 bytes), the queue's notify address, 8 bytes of device
  config, and the DMA block's fixed layout.
- One request at a time (`io` takes `&mut self`, under the sdk's lock):
  the device owns the descriptors and buffers only between the notify
  and the used index moving. A request that times out marks the device
  broken, and nothing is submitted again.
- `Drop` resets the device before freeing its DMA; if the reset fails
  the DMA is kept and the kernel reports the driver as leaked.
