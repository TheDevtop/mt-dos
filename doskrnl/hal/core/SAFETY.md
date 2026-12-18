# doskrnl-hal-core safety

## Why `unsafe`

The HAL traits describe operations whose misuse breaks memory or interrupt
safety: IRQL changes, address-space switches, context switches, thread
pointers, port I/O and MMIO mapping.

## Where

No `unsafe` blocks. Only `unsafe fn` declarations in `HalCpuCore`, `HalCpu`
and `HalPlatform`, each with a `# Safety` section stating what the caller
must guarantee.

## Invariants

- **IRQL:** `raise_irql`/`lower_irql` pair up in LIFO order on one CPU.
- **Aliasing and lifetime:** `switch_address_space` only takes roots that
  map the kernel half; `context_switch` frames are uniquely borrowed.
- **User memory:** `copy_from_user`/`copy_to_user` are safe to call because
  implementations must bound the range to the lower half (`user_range_ok`)
  and turn faults into `DOS_ERR_ACCESS`.
- **MMIO:** `map_mmio` callers own the device range and never map it twice
  with different attributes.
