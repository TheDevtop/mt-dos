# mtdll-ldr safety

* Why: the loader reads ELF structures in mapped memory, writes
  relocations into it, maps and unmaps images, and calls an exe entry that
  is only an address.
* Where: `src/reloc.rs` (`relocate_self`, `relocate`), `src/elf.rs`
  (`Image::read`, `Image::get`, `map_dll`), `src/registry.rs` (unmapping,
  RELRO), `src/lib.rs` (`start`, `main`, fini and reap).
* Invariants:
  * `relocate_self` runs before anything else of mtos.dll: it reads only its
    argument and the image, its arithmetic wraps, and it applies only
    `RELATIVE`. Nothing reaches a GOT slot or a pointer in mtos.dll's data
    before it returns.
  * `Image::read` is given only the bias of an image whose first `PT_LOAD`
    maps its ELF header and phdrs (`tgt/exe.ld`, `tgt/dll.ld`): the kernel
    mapped exe and mtos.dll, or `map_dll` after checking the file. Every
    later read goes through `Image::get`, which requires the range inside
    one `PT_LOAD`.
  * A relocation is written only inside a writable `PT_LOAD`
    (`Image::writable`), while the registry lock is held.
  * RELRO is made read-only only after every relocation of its module.
  * A module is unmapped only once out of the table and finalized; the
    exe, mtos.dll and the exe's `DT_NEEDED` are pinned and never unmapped.
