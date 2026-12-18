# sys-test safety

## Why `unsafe`

A driver talks to the kernel through the raw C ABI of `base-kabi`: the
`HostApi` pointer, the vtable it fills in, and its own state block from
host pool, reached through `drv_ctx`.

## Where

`lib.rs` only: calls through `HostApi`, writing the vtable, and the
state block.

## Invariants

- The `HostApi` pointer stays valid while the driver is loaded.
- The state block lives from `mt_driver_entry` to `on_unload`; a spin
  flag in it lets one thread at a time touch the fid table.
