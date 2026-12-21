# sys-usbstor safety

## Why `unsafe`

Only what `sdk_kdrv::export_kdrv!` expands to: the exported
`mt_driver_entry`, its note sections and the call into `sdk_kdrv::entry`.

## Where

The `export_kdrv!(Stor)` line in `lib.rs`. The device is reached only
as a client of `\srv\usb0`: no MMIO, DMA or IRQs of its own.

## Invariants

Those of `sdk/kdrv/SAFETY.md`.
