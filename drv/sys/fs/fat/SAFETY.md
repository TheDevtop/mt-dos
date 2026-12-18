# sys-fat safety

## Why `unsafe`

Only what `sdk_kdrv::export_kdrv!` expands to: the exported
`mt_driver_entry`, its note sections and the call into `sdk_kdrv::entry`.

## Where

The `export_kdrv!(Fat)` line in `lib.rs`; the file system itself is safe
Rust, talking to `\srv\blk0` through `sdk_kdrv::Host::call`.

## Invariants

Those of `sdk/kdrv/SAFETY.md`.
