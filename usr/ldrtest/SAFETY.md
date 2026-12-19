# usr-ldrtest safety

A test program, installed as `C:\DOS\Programs\sm.exe` until `sm.exe` exists
(roadmap Slice 6), that calls `dos.dll` through its raw C ABI, before
`sdk-std` wraps it.

* `unsafe` is unavoidable: every call through the `extern "C"` block is
  `unsafe`, and the heap checks write through the pointers `DosHeapAlloc`
  returns.
* Only `src/main.rs` uses it.
* Invariants: every `DosBuf`/`DosMutBuf` and output pointer passed names a
  live local or static of the size given; heap blocks are written only
  within the size they were allocated with and freed with that size and
  alignment; the thread argument is an `AtomicU32` that outlives the
  thread, which is waited for before it goes.
