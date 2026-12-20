# mtoskrnl-hal-plat-vm safety

## Why `unsafe`

The early consoles drive UART registers: x86 ports through
`HalCpuCore::port_*` and PL011 MMIO through volatile pointers.

## Where

Only `src/lib.rs`: `Uart16550::{rd, wr}`, `Pl011::{new, rd, wr}` and
`Console::from_boot`.

## Invariants

- Each console owns its UART's ports or register block exclusively.
- PL011 registers are reached at `MMIO_BASE + phys`, which the bootloader
  maps as device memory; `from_boot` trusts `BootInfo` for that.
- Polled only; no interrupts, DMA or IRQL dependencies, so the consoles are
  usable at any IRQL.
