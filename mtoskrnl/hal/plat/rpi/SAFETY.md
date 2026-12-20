# mtoskrnl-hal-plat-rpi safety

## Why `unsafe`

The VideoCore mailbox, the PCIe root complex and the Mini UART are MMIO,
and the mailbox's property buffer is DMA memory the VideoCore reads and
writes.

## Where

Only `src/rpi.rs`, inside `#[cfg(target_arch = "aarch64")]`. Reading the
device tree (`probe`) is safe code.

## Invariants

- **Mappings:** `Rpi::new` maps the mailbox and the PCIe register block
  through the caller's `map`, for good, from a `Config` that `probe` read
  from this machine's device tree; every access stays inside them.
- **Property buffer:** one page below the VideoCore's window (`/soc`
  `dma-ranges`), owned by the platform. It is cleaned to the point of
  coherency before the mailbox write and invalidated after the reply, and
  used only during boot, one call at a time.
- **PCI config:** the `EXT_CFG_INDEX`/`EXT_CFG_DATA` pair is used only
  under the rank-85 lock. Only the root port's function 0 and the single
  device on its secondary bus are reached, and the latter only with the
  link up, so no access targets a function that cannot answer.
- **Mini UART:** built only from the address the bootloader mapped in
  its MMIO window and named in `BootInfo`; the console owns it alone.
- **Power:** PSCI is only called through `mtoskrnl-hal-cpu-aarch64`.
