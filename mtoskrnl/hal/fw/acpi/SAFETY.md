# mtoskrnl-hal-fw-acpi safety

## Why `unsafe`

ACPI tables are physical memory the kernel reaches through the HHDM.

## Where

Only `find_madt_hhdm`, which turns HHDM addresses into byte slices. All
parsing (`find_madt`, `parse_madt`) is safe code over slices with checked
lengths and checksums.

## Invariants

- The caller guarantees every table reachable from the RSDP lies in RAM
  mapped at `hhdm + phys` and is not modified while parsing.
- Slices are created only for lengths the tables declare, and address
  arithmetic is checked.
- No IRQL, DMA or MMIO concerns: the code only reads.
