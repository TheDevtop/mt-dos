# dosdll-sys safety

* Why: entering the kernel takes an instruction no safe Rust can issue
  (`syscall` on amd64, `svc #0` on aarch64), and the kernel reads and writes
  user memory through the addresses passed in registers.
* Where: `src/arch/amd64.rs` and `src/arch/aarch64.rs` hold the one trap
  stub each; `src/lib.rs` wraps it per call.
* Invariants:
  * The register contract matches `doskrnl/ex/src/syscall.rs`: amd64
    `rax` = `DOS_SYS_*`, arguments in `rdi, rsi, rdx, r10, r8, r9`,
    `DosStatus` back in `rax`, `rcx`/`r11` clobbered; aarch64 `x8` =
    `DOS_SYS_*`, arguments in `x0`-`x5`, `DosStatus` back in `x0`.
  * A safe wrapper passes only addresses of its own locals and of the
    slices it was given, with their exact lengths, so the kernel can write
    nowhere else.
  * Wrappers that change the caller's mappings, thread pointer or thread
    (`unmap_view`, `protect_view`, `set_thread_pointer`, `create_thread`,
    `exit_thread`, `read_async`) are `unsafe fn`, and the caller upholds
    what their `# Safety` sections say.
