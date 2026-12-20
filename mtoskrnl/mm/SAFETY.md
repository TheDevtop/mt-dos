# mtoskrnl-mm safety

## Why `unsafe`

Sections are made of physical frames that the kernel fills and copies
through the HHDM, and views put those frames into user page tables.

## Where

- `section.rs`: `page_of`, the byte view of a section's frame.
- `lib.rs`: `map_user`/`unmap_user` calls, and `free_space` in
  `AddressSpace`'s `Drop`.

## Invariants

- **Frame ownership:** every frame belongs to exactly one `Section`, which
  frees it on drop. A view holds an `Arc` of its section, so a frame stays
  allocated while any page table maps it. Writable views of file sections
  get their own copy, so shared frames are never mapped writable.
- **Kernel writes:** the kernel writes a section's frames only while making
  it (zeroing, file reads, copies) or for `AddressSpace::write`, which the
  kernel uses on a new process before any of its threads run.
- **Teardown:** `AddressSpace` frees its page tables on drop. The last
  reference may only be dropped once no thread runs on the space:
  `mtoskrnl-ps` has every exiting thread call
  `mtoskrnl_ke_ts::leave_user_space` first.
