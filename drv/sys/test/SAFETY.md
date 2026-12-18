# sys-test safety

## Why `unsafe`

Only what `sdk_kdrv::export_kdrv!` expands to: the exported
`mt_driver_entry`, its note sections and the call into `sdk_kdrv::entry`.

## Where

The `export_kdrv!(Test)` line in `lib.rs`; the driver itself is safe
Rust over `sdk_kdrv::Host` and `base_proto::Server`.

## Invariants

Those of `sdk/kdrv/SAFETY.md`.
