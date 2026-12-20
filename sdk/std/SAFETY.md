# sdk-std safety

* Why: every call into `mtos.dll` crosses its C ABI, and an exe needs
  unsafe attributes (`no_mangle` on `_start`, `link_section` for the note)
  that `#![forbid(unsafe_code)]` programs cannot write themselves.
* Where: `src/ffi.rs` declares the `mtos.dll` imports (those taking only
  numbers as `safe fn`); `src/fid.rs`, `src/process.rs` and `src/lib.rs`
  call them; `exe!` in `src/lib.rs` carries `#[allow_internal_unsafe]` so
  its unsafe attributes expand in the program's crate.
* Invariants:
  * Every pointer passed to `mtos.dll` is to a live local, slice or `&str`
    of the length passed, for the call's duration; the kernel copies
    whatever it keeps (`MtCreateProcess`'s startup info and argv).
  * `Fid` and `Process` own their fid or handle: it is given back exactly
    once, on drop (`Fid::remove` forgets the `Fid`, as `MtRemove` always
    clunks).
  * The startup info (`args`, `stdin`...) is read only after mtos.dll has
    stored it and stays mapped read-only for the process's life.
  * `Heap` gives `MtHeapFree`/`MtHeapRealloc` the size and align each
    block was allocated with, as `GlobalAlloc` guarantees.
