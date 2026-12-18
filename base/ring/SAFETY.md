# base-ring safety

## Why `unsafe`

The rings live in a shared memory region that may be mapped into several
address spaces at once. Rust references cannot describe memory that another
process writes, so the region is handled as a raw pointer.

## Where

Only `src/lib.rs`:

- `Region::index` and `Region::seq` turn header and slot words into
  `&AtomicU32` with `AtomicU32::from_ptr`.
- `write`, `read`, `push` and `pop` copy record bytes with
  `ptr::copy_nonoverlapping`.
- The constructors are `unsafe fn` and the handles carry `unsafe impl Send`
  (and `Sync` for `MpscProducer`).

## Invariants

- **Lifetime:** the caller of each constructor keeps the region mapped,
  readable and writable for as long as the handle lives.
- **Alignment and size:** `Region::new` requires a 64-byte-aligned base, a
  128-byte header and a power-of-two slot count that fills the rest of the
  region exactly. Header words sit at offsets 0 and 64; slot sequence words
  are 8-byte aligned.
- **Aliasing:** header and sequence words are only ever touched atomically.
  Data bytes are copied only by the side that currently owns them under the
  protocol: SPSC bytes between tail and head belong to the consumer, the rest
  to the producer; an MPSC slot belongs to the producer that won the CAS on
  its position until it publishes `seq = pos + 1`, then to the consumer until
  it publishes `seq = pos + cap`.
- **Ordering:** owners publish with `Release` and observe the peer with
  `Acquire`, so data written before a publish is visible after it.
- **Hostile peers:** each side keeps its own index privately and reads the
  peer's index once per call. SPSC rejects any snapshot where the distance
  between head and tail exceeds the capacity; MPSC rejects a slot sequence
  that is ahead of an unmoved head. All offsets are masked by `cap - 1`
  before use, so a bad index can never address memory outside the region.
  A hostile peer can still write data bytes while we copy them. That race is
  confined to plain bytes inside the region: copied records are treated as
  untrusted input and never used as pointers or lengths without validation.
- **IRQL, DMA, MMIO:** not applicable; the crate does no blocking, no
  allocation and no device access.
