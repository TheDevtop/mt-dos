# mtdll-dll safety

* Why: the mtos.h exports take raw pointers from C callers; the entry stub
  `LdrInitializeThunk` must run before anything is relocated, with only
  registers and the stack.
* Where: `src/lib.rs` only.
* Invariants:
  * Slices are made from `MtStr`/`MtBuf`/`MtMutBuf` only by `buf` and
    `buf_mut`: length 0 is never dereferenced; otherwise the pointer is
    non-null, the length at most `isize::MAX`, and the range does not wrap.
    The rest is the C caller's contract, as each export's `# Safety` says.
  * Output pointers are checked non-null before any work; `MtQueryTime`
    alone takes null ones.
  * `LdrInitializeThunk` takes mtos.dll's base PC-relatively from
    `__ehdr_start` and only calls `mtdll_ldr::start` and `main` directly:
    no GOT before `relocate_self`.
