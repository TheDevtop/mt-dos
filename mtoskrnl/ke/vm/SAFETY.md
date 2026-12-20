# mtoskrnl-ke-vm safety

## Why `unsafe`

The memory core turns physical frames into kernel memory: it reads and
writes RAM through the HHDM, edits the kernel page tables, maps device
memory and implements `GlobalAlloc`.

## Where

- `lib.rs`: the PFN array placed in usable RAM, frame zeroing, page-table
  calls, MMIO mapping, the sys-*.sys window (`map_sys`, `unmap_sys`),
  kernel stacks and the `GlobalAlloc` impl.
- `heap.rs`: free-list links stored inside free blocks.

## Invariants

- **Ownership:** a frame with a count of zero belongs to nobody; `alloc`
  makes the caller its sole owner. The PFN array's own frames are
  reserved, so nothing else is ever placed there.
- **HHDM:** every RAM frame is mapped at `HHDM_BASE + phys`, so a frame's
  owner may use it through that address.
- **Trampoline:** the lower half is cleared (and the TLB flushed) before
  `BootReclaimable` memory is released, since it holds the loader's code.
- **Boot bundle:** `reclaim` of `BootBundle` comes after Phase 1; the
  loaded drivers' images are copies, so nothing points into it.
- **Heap:** a pool block of class c is `16 << c` bytes, aligned to its size
  inside a page-aligned page; free blocks hold only their next link. Page
  runs are freed with the layout they were allocated with.
- **Stacks:** freed kernel stacks stay mapped and hold the free-list link
  in their lowest word; nothing runs on a stack once it is freed.
- **User spaces:** `map_user` only maps lower-half addresses; the caller
  keeps the frame alive while mapped (`mtoskrnl-mm` sections). `free_space`
  frees only table pages, never mapped frames, and runs once no CPU uses
  the root.
- **Locks:** the heap lock (rank 60) is taken before the frame/page-table
  lock (rank 70), never the reverse.
