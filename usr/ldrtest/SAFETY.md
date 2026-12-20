# usr-ldrtest safety

A test program, installed as `C:\MTOS\Programs\sm.exe` until `sm.exe` exists
(roadmap Slice 6), that calls `mtos.dll` through its raw C ABI, before
`sdk-std` wraps it.

* `unsafe` is unavoidable: every call through the `extern "C"` block is
  `unsafe`, and the heap checks write through the pointers `MtHeapAlloc`
  returns.
* Only `src/main.rs` uses it.
* Invariants: every `MtBuf`/`MtMutBuf` and output pointer passed names a
  live local or static of the size given; heap blocks are written only
  within the size they were allocated with and freed with that size and
  alignment; the thread argument is an `AtomicU32` that outlives the
  thread, which is waited for before it goes.
