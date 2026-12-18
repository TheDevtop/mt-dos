# dos-boot-vid safety

## Why `unsafe`

The console writes pixels straight into the GOP framebuffer.

## Where

`Console::new` (the caller vouches for the framebuffer) and the single
volatile store in `Console::put`.

## Invariants

- Every pixel offset is computed with checked arithmetic and must satisfy
  `offset + 4 <= fb.size` before the store.
- The framebuffer is never read back (scrolling clears and wraps), so
  write-combining or uncached mappings are safe.
- Only one console writes a framebuffer at a time.
