# sys-ps2kbd safety

## Why `unsafe`

Only what `sdk_kdrv::export_kdrv!` expands to: the exported
`mt_driver_entry`, its note sections and the call into `sdk_kdrv::entry`.

## Where

The `export_kdrv!(Kbd)` line in `lib.rs`. Port I/O goes through the
kernel's allowlist (`0x60`, `0x64`); the isr touches only the atomic
scancode ring.

## Invariants

Those of `sdk/kdrv/SAFETY.md`.
