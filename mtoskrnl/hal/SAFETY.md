# mtoskrnl-hal safety

## Why `unsafe`

It forwards the CPU crates' `unsafe` bring-up functions, keeps the boot
console in `static mut`s and draws on the GOP framebuffer.

## Where

- `src/lib.rs`: `CONSOLE`, written once by `early`.
- `src/fb.rs`: pixel writes to the framebuffer.
- `src/amd64.rs`, `src/aarch64.rs`: the console UART's statics, written
  once from `early`; firmware tables through the HHDM, and forwarding to
  the CPU crate's `init`, interrupt controller and timer. `src/aarch64.rs`
  also: the `RPI`/`VIRT` platform statics, written once by
  `init_platform`, and QEMU virt's ECAM config space.

## Invariants

- **Console:** `early` is the kernel's first call and the only writer of
  `CONSOLE` and of the UART statics; every reader comes after it.
- **Framebuffer:** drawn at `MMIO_BASE + phys_base`, where the bootloader
  mapped it, by the console alone, under its rank-255 lock. Every pixel
  offset is checked against `BootFramebuffer::size`, after `Screen::new`
  has checked the geometry fits in it; nothing reads framebuffer memory.
- **Bring-up order:** `early`, `init` (interrupts off, boot stack), then
  `init_interrupts`, `init_timer`, `enable_interrupts`, each once, as their
  `# Safety` sections say.
- **Firmware tables:** the MADT and the DTB are read through the HHDM in
  `init`, before `vm::init` reclaims boot-time memory; only plain values
  are kept from them. `dt_devices` reads the DTB again later: it is the
  bootloader's copy, `FirmwareData`, which the kernel never frees or
  writes.
- **Interrupt controllers:** mapped through the caller's `map` once and
  kept for good; the CPU crate owns every access afterwards.
- **QEMU virt ECAM:** the first buses of the DT's `pci-host-ecam-generic`
  window (at most 16, 1 MiB each) are mapped through the caller's `map`
  once and kept; a config access is checked to land inside them (bus in
  range, device below 32, function below 8, offset below 256 and aligned
  to its width) before it is made, and buses past them read as absent.
