# mtoskrnl-hal safety

## Why `unsafe`

It forwards the CPU crates' `unsafe` bring-up functions and keeps the
boot console in a `static mut`.

## Where

- `src/lib.rs`: `CONSOLE`, written once by `early`.
- `src/amd64.rs`, `src/aarch64.rs`: firmware tables through the HHDM, and
  forwarding to the CPU crate's `init`, interrupt controller and timer.

## Invariants

- **Console:** `early` is the kernel's first call and the only writer of
  `CONSOLE`; every reader comes after it.
- **Bring-up order:** `early`, `init` (interrupts off, boot stack), then
  `init_interrupts`, `init_timer`, `enable_interrupts`, each once, as their
  `# Safety` sections say.
- **Firmware tables:** the MADT and the DTB are read through the HHDM in
  `init`, before `vm::init` reclaims boot-time memory; only plain values
  are kept from them.
- **Interrupt controllers:** mapped through the caller's `map` once and
  kept for good; the CPU crate owns every access afterwards.
