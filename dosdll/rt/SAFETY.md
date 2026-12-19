# dosdll-rt safety

* Why: a heap hands out raw memory and keeps its freelists inside freed
  blocks; TLS is laid out by hand and installed through a register; thread
  entry needs a stub that moves the stack pointer; init/fini arrays are
  function pointers read out of a module's memory.
* Where: `src/lib.rs` (`Mutex`, the startup info read in `abort`),
  `src/heap.rs`, `src/tls.rs` (layout, `init`, the naked `thread_start`),
  `src/arrays.rs`.
* Invariants:
  * `Mutex<T>` hands out `data` only through a `Guard`, and a `Guard` exists
    only while `state` is non-zero and owned by its thread.
  * Heap: a small block of class `c` is `16 << c` bytes, at least 16, and
    aligned to `min(16 << c, 4096)`; a free one holds the next free block's
    address in its first word. Blocks over 32 KiB or aligned past a page
    are views of their own section, unmapped by `free` with the size
    rounded to pages. `free` and `realloc` trust the caller's size and
    align, as `DosHeapFree`/`DosHeapRealloc` require.
  * TLS: `add` runs only before any thread has TLS (loader startup, single
    threaded); `size()` covers the blocks, the 16-byte TCB and alignment
    slack, so `init` writes only inside the area the entry stub took off
    the new thread's stack. Templates are read from mapped, relocated
    modules. amd64's TCB starts with the thread pointer itself.
  * `thread_start` is entered only by the kernel with a `Start` that
    `create_thread` allocated for that thread alone; it is freed once read.
  * `arrays::run` is given only relocated `DT_INIT_ARRAY`/`DT_FINI_ARRAY`
    ranges of Ready modules, bounds-checked by the loader.
