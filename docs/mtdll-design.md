# MtOS `mtos.dll` (`mtdll/`) Design & Requirements Specification

| Field | Value |
| :--- | :--- |
| **Runtime Binary** | `mtos.dll` (built from `mtdll/dll`, crate `mtdll-dll`) |
| **Source Crates** | `mtdll-sys` · `mtdll-rt` · `mtdll-ldr` · `mtdll-dll` |
| **Binary Format & Privilege** | ELF64 `ET_DYN` (`.dll` extension, `MT_KIND_DLL`), Ring 3 (`amd64`) / EL0 (`aarch64`) |
| **Language & Safety** | Rust `#![no_std]`, zero external crates, minimal audited `unsafe` (`SAFETY.md`) |
| **ABI Version** | `MTOS_API_VERSION = 1` (`mtos.h`, `extern "C"` ABI) |
| **Runtime Dependencies** | **None** (`mtos.dll` MUST have zero `DT_NEEDED` entries) |
| **Primary Targets** | `amd64` QEMU/OVMF (**M1**) · `aarch64` CI compile (**M1**) & Pi 4 / 400 (**M2**) |
| **Document Version** | 1.1 (Reconciled with Decisions `13A`–`33A` / `22B`) |

**Companion Documents:**
* **Overall philosophy, constraints, DAG, ELF64 & `base-proto`:** `mtos-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `mtoskrnl-design.md`
* **Ordered slices, verification gates & Milestones 1–3:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Purpose, Role & Design Philosophy

`mtos.dll` (`mtdll/`) is the **sole Ring 3 system runtime library** required by every native MtOS program (`*.exe`) and Ring 3 driver server (`udrv-*.exe`). It is the single boundary between user space and `mtoskrnl.exe` (`mtoskrnl/ex`), fulfilling the combined role of syscall gateway, dynamic loader (`Ldr*`), minimal segregated-freelist heap/startup runtime, and canonical C ABI (`mtos.h`).

Core design principles:

1. **One Runtime Library (Decision 8A & Rule 10):** Regular `main()` programs, `sdk-std`, optional C runtimes (`sdk/crt`), and the future Rust `library/std` PAL (`pal::mtos`) MUST link **only `mtos.dll`**. MtOS explicitly rejects multi-DLL runtime webs (`kernel32.dll`, `msvcrt.dll`, `ntdll.dll`).
2. **Kernel-Cached, Always-Mapped Entry:** `mtoskrnl-mm` caches a read-only/RX section of `C:\MTOS\Library\mtos.dll` during Phase 1 boot and maps it copy-on-write into every new process. `PT_INTERP` is unused; `mtoskrnl-ps` starts thread 0 of every process directly at `mtos.dll!LdrInitializeThunk`—not at the executable's `e_entry`.
3. **Strict Isolation of Trap Stubs:** `mtdll-sys` is the **only** user-mode component allowed to contain architecture-specific syscall trap assembly (`amd64` / `aarch64`). Applications and SDKs never emit raw trap instructions or depend on kernel trap numbering directly.
4. **Eager, Hardened Dynamic Loading:** `mtdll-ldr` parses ELF64 **program headers (`phdr`) only** (ignoring `shdr`), reserves contiguous virtual spans via `MtReserveRange` (**13A**), resolves all `DT_NEEDED` dependencies exclusively from `\lib\` (**27A**) eagerly (`DF_BIND_NOW`, no lazy PLT stubs), applies `PT_GNU_RELRO`, and enforces strict $\text{W} \oplus \text{X}$ before any executable constructor or `e_entry` runs.
5. **Minimal, Safe C ABI Surface:** `mtos.dll` exposes flat `extern "C"` functions returning `MtStatus` (`u32`, `0 = MTOS_OK`) and handles raw buffer/pointer validation with checked arithmetic. Higher-level ergonomics (RAII `MtFid`, Rust slices, `Result`) live above `mtos.dll` in `sdk/std` (`sdk-std`).

### 1.1 Out of Scope for `mtos.dll`

* Naming or emulating legacy Windows libraries (`ntdll.dll`, `kernel32.dll`, `msvcrt.dll`) or `Nt*` syscall names.
* Win32, POSIX, or OS/2 compatibility layers, POSIX `/` root paths, NT UNC paths, or BSD socket APIs.
* Parsing TOML or configuration files (**3A** — strictly inside `sm.exe`).
* Lazy PLT symbol binding (forbidden in favor of `-z now` / `DF_BIND_NOW`).
* Circular `DT_NEEDED` dependency resolution (rejected with `MTOS_ERR_BAD_FORMAT` per **26B**).
* Side-by-side exe-directory DLL fallback or dynamic TLS (`DTV`, `__tls_get_addr`, `R_AARCH64_TLSDESC`) in runtime `LdrLoad` DLLs in M1 (**27A**).
* Multi-user identity/security token APIs, Registry APIs, COM/RPC, or GUI/windowing APIs (`sdk/draw` in M3).
* Owning full language standard libraries (`sdk-std`, `sdk/crt`, and `pal::mtos` live outside `mtdll/`).

---

## 2. Hard Constraints, Acyclic DAG & `unsafe` Governance

All global rules from `mtos-design.md` apply, plus these `mtdll/`-specific rules:

### 2.1 `mtdll/` Crate Dependency Matrix

| Layer | Crate | Path | Allowed Internal Dependencies | External Deps | `unsafe` Policy |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **DLL** | `mtdll-sys` | `mtdll/sys` | `base-abi` | Zero | Minimal audited (asm trap stubs, `SAFETY.md`) |
| **DLL** | `mtdll-rt` | `mtdll/rt` | `mtdll-sys`, `base-rtl`, `base-abi` | Zero | Minimal audited (`SAFETY.md`) |
| **DLL** | `mtdll-ldr` | `mtdll/ldr` | `mtdll-sys`, `mtdll-rt`, `base-rtl`, `base-abi` | Zero | Minimal audited (`SAFETY.md`) |
| **DLL** | `mtdll-dll` | `mtdll/dll` | `mtdll-ldr`, `mtdll-rt`, `mtdll-sys`, `base-abi` | Zero | Minimal audited (C exports, `SAFETY.md`) |

*Rules:*
* **MUST** maintain strict upward layering: `base-abi` -> `mtdll-sys` -> `mtdll-rt` -> `mtdll-ldr` -> `mtdll-dll`. **No** cyclic imports.
* **MUST NOT** depend on any `mtoskrnl/*`, `base/bootabi`, `boot/*`, `sdk/*`, or `drv/*` crate.
* **MUST** declare `#![no_std]` in all four crates (no dynamic allocation before `mtdll-rt` heap init).
* **MUST** keep zero third-party `crates.io` dependencies across all of `mtdll/`.
* **MUST** NOT contain `PT_TLS` or rely on GOT/static-pointer accesses inside `mtdll-*` code executed before bootstrap Step 2 finishes relocating `mtos.dll`.

### 2.2 Required `unsafe` Lints & Safety Documentation

All four crates **MUST** enable:

```rust
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]
```

Each crate **MUST** satisfy three-tier safety documentation:
1. **`// SAFETY:`** comment immediately above every `unsafe { ... }` block and `unsafe impl`.
2. **`# Safety`** doc section on every `unsafe fn` and `unsafe trait`.
3. **`SAFETY.md`** in the crate root (`mtdll/{sys,rt,ldr,dll}/SAFETY.md`) detailing: (a) why `unsafe` is unavoidable, (b) exact modules allowed to use `unsafe`, and (c) invariants governing pointer reconstruction, alignment, `MtBuf`/`MtMutBuf` bounds, $\text{W} \oplus \text{X}$ transitions, TLS pointers, and heap metadata.

### 2.3 Security & Arithmetic Requirements

1. **Checked Arithmetic:** Every pointer-plus-length check, ELF64 header/phdr/relocation/TLS calculation, heap size/alignment rounding, and buffer copy MUST use `checked_add`, `checked_mul`, and `checked_sub`.
2. **Checked Slice Reconstruction:** At the `extern "C"` boundary in `mtdll-dll`, reconstruct slices from `MtStr`, `MtBuf`, and `MtMutBuf` only after validating:
   * If `len == 0`, return an empty slice without dereferencing `ptr`.
   * If `len > 0`, `ptr` MUST be non-null, `len <= isize::MAX`, and `ptr as usize + len` must not overflow.
   * For `MtStr`, validate UTF-8 where contractually required; reject interior NUL bytes (`\0`) for paths and module/symbol names.
3. **No Unwinding Across C ABI:** Use `"panic-strategy": "abort"` and route fatal unrecoverable errors through `MtAbort`.
4. **No Path Lookups in Binary Load Syscalls:** `mtdll-ldr` opens `*.dll` files via `MtWalk` -> `MtOpen` (read-only) and passes the open `MtFid` into `MtCreateSection` (never a path string).
5. **Naming Rule (Rule 13):** Exported syscalls use `Mt<Action>`, errors use `MtStatus`, and loader APIs use `Ldr*`. Never emit `Nt*` or `ntdll.dll` names.

---

## 3. Repository Structure & Build/Link Contract

### 3.1 Canonical Directory Layout

```text
mtdll/                         # Sole runtime library -> mtos.dll
  sys/                          # Crate: mtdll-sys
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Safe/typed wrappers over raw trap invocations
      arch/
        amd64.rs                # amd64 Ring 3 syscall trap stub
        aarch64.rs              # aarch64 EL0 svc #0 trap stub
  rt/                           # Crate: mtdll-rt
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Runtime init state, MtStartupInfo, MtExitProcess, MtAbort
      heap.rs                   # Segregated-freelist/slab arena (29A) + futex lock
      tls.rs                    # Static PT_TLS layout, TCB / MtSetThreadPointer
      arrays.rs                 # DT_INIT_ARRAY / DT_FINI_ARRAY invocation helpers
  ldr/                          # Crate: mtdll-ldr
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # LdrInitializeThunk, LdrLoad, LdrUnload, LdrGetSymbol
      elf.rs                    # base_rtl::elf64 consumer, DT_NEEDED, PT_DYNAMIC parsing
      reloc.rs                  # DT_RELA: RELATIVE, GLOB_DAT, JUMP_SLOT, 64, static TLS
      registry.rs               # Loaded module graph (pre-seeded mtos.dll), refcounts, symtab
  dll/                          # Crate: mtdll-dll (cdylib -> mtos.dll)
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Composition root exporting mtos.h C ABI & .mtnote PT_NOTE
```

### 3.2 ELF64 Container & Linker Contract (`tgt/dll.ld`)

| Property | `mtos.dll` | Secondary `*.dll` | `*.exe` (loaded alongside `mtos.dll`) |
| :--- | :--- | :--- | :--- |
| **Container** | ELF64 `ET_DYN`, LE | ELF64 `ET_DYN`, LE | ELF64 `ET_DYN`, LE |
| **`e_machine`** | `62` (`amd64`) / `183` (`aarch64`) | Same | Same |
| **`DT_NEEDED`** | **FORBIDDEN (zero entries)** | Allowed (e.g., `mtos.dll`) | Allowed (e.g., `mtos.dll`) |
| **`DT_SONAME`** | Exact `mtos.dll` (**no `lib*.so`**) | Exact file name (e.g., `foo.dll`) | None |
| **`PT_INTERP`** | Unused | Unused | Unused |
| **`PT_NOTE` (`"MTOS\0"`, `namesz=5`)** | `MT_KIND_DLL` (`0x4D54_0002`), `abi_version = 1` | `MT_KIND_DLL` (`0x4D54_0002`), `abi_version = 1` | `MT_KIND_EXE` (`0x4D54_0001`), `abi_version = 1` |
| **Relocations** | `DT_RELA`, `RELATIVE` only | `DT_RELA`: `RELATIVE`, `GLOB_DAT`, `JUMP_SLOT`, `64`, static TLS (startup deps only) | Same as startup `*.dll` |
| **`PT_TLS`** | **FORBIDDEN** (bootstrap safety) | Startup deps OK; **FORBIDDEN** in `LdrLoad` (M1, **27A**) | Allowed |
| **`DT_INIT_ARRAY`** | Allowed (runs post-bootstrap) | Allowed | Allowed |
| **`PT_GNU_RELRO`** | **Required** (`-z now -z relro`) | **Required** (`-z now -z relro`) | **Required** (`-z now -z relro`) |
| **Stack (`PT_GNU_STACK`)** | Non-executable (`PF_X == 0`) | Non-executable (`PF_X == 0`) | Non-executable (`PF_X == 0`) |
| **Memory Protection** | Strict $\text{W} \oplus \text{X}$ (`-z separate-code`) | Strict $\text{W} \oplus \text{X}$ | Strict $\text{W} \oplus \text{X}$ |

**Required Target & Linker Flags (`tgt/`):** `"relocation-model": "pic"`, `-z separate-code`, `-z max-page-size=4096`, `-z noexecstack`, `-z now`, `-z relro`. Installed canonically at `C:\MTOS\Library\mtos.dll` (bound to `\lib\mtos.dll` during kernel Phase 1).

---

## 4. Sub-Crate Design & Functional Requirements

### 4.1 `mtdll-sys` (`mtdll/sys`) — Syscall Trap Layer

* **Purpose:** Translate typed calls from `mtdll-rt`, `mtdll-ldr`, and `mtdll-dll` into Ring 3 -> Ring 0 / EL0 -> EL1 kernel traps using syscall IDs defined solely in `base-abi`.
* **Architecture Isolation:**
  * `arch/amd64.rs`: `syscall` instruction preserving callee-saved registers and clobbers per trap ABI.
  * `arch/aarch64.rs`: `svc #0` preserving callee-saved registers.
  * Exact register assignments for syscall ID, arguments, and `MtStatus` return MUST stay synchronized between `mtdll/sys/src/arch/*` and `mtoskrnl/hal/cpu/*` (`SyscallHandler` dispatch). `amd64`: `rax` = `MTOS_SYS_*`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, `MtStatus` back in `rax`; `rcx`/`r11` are clobbered.
  * Each `MtStr`/`MtBuf`/`MtMutBuf` takes two argument registers (pointer, length). A call needing more than six words passes a single pointer to a packed argument struct instead: today only `MTOS_SYS_CREATE`, with `MtCreateArgs { dir_fid: u32, mode: u8, kind: u8, _pad: u16, name: MtStr, out_fid, out_qid, out_iounit }` (`base-abi`).
* **Requirements:**
  * Convert raw trap return codes strictly into `MtStatus`.
  * Pass `MtStr`/`MtBuf`/`MtMutBuf` as explicit `(ptr, len)` pairs—never rely on implicit NUL-terminated C strings.
  * Support full `MTOS_API_VERSION = 1` surface (**14A**), including `MtWaitProcess`, `MtWaitThread`, `MtCloseHandle`, `MtSetCwd`/`MtGetCwd`, `MtWstat`, `MtMapRing`, `MtSetThreadPointer`, `MtPostSrv`, `MtReserveRange`, `desired_addr` on `MtMapView`, `len` on `MtUnmapView`, and `cap_mask` on `MtCreateProcess`.
  * Expose internal raw `raw_exit_process(code)` trap used by `mtdll-rt::exit_process` and `mtdll-rt::abort` (**28A**).

### 4.2 `mtdll-rt` (`mtdll/rt`) — Minimal Native Runtime

* **Purpose:** Provide process-local startup state, the segregated-freelist/slab heap allocator, static TLS helpers, constructor/destructor execution, cooperative exit wrapper, and fatal abort handling—zero external CRT required.
* **Requirements:**
  1. **Startup Info Storage:** Store the immutable `MtStartupInfo` pointer (already deep-copied and rebased into child space by `mtoskrnl-ps`) received by `LdrInitializeThunk` and expose it via `MtGetStartupInfo()`.
  2. **Native Segregated-Freelist / Slab Heap (Decision 29A):**
     * Backed by 64 KiB–1 MiB anonymous kernel memory sections (`MtCreateSection(chunk, RW, MTOS_INVALID_FID, &sec)` + `MtMapView(..., NULL, ...)` / `MtUnmapView(addr, len)`)—never one syscall per allocation and no POSIX `brk`/`sbrk`/`mmap`.
     * Maintain power-of-two size classes (e.g., 16 B through 32 KiB) in segregated freelists carved from arenas; oversized requests (> 32 KiB) map dedicated rounded-page sections directly and return them on free.
     * Validate `align` (non-zero power of two) and guard all size rounding with checked arithmetic.
     * Predictable edge cases: `MtHeapAlloc(0, align)` returns a unique aligned non-null sentinel (or null consistently documented; use non-null dangling aligned pointer matching Rust `GlobalAlloc` contract or return `NULL` only for OOM—standardize on aligned non-null sentinel for `size == 0` when `align` valid, no-op on `MtHeapFree(sentinel_or_null, 0, align)`). `MtHeapRealloc(NULL, 0, new_size, align)` behaves like `MtHeapAlloc(new_size, align)`; `MtHeapRealloc(ptr, old_size, 0, align)` frees `ptr` and returns the zero-size sentinel/`NULL`; otherwise copies `min(old_size, new_size)` bytes and frees `ptr` only after the new allocation succeeds (null on OOM without corrupting old block).
     * Keep explicit `(ptr, size, align)` ABI for `sdk-std`; `sdk/crt` layers malloc size headers above `MtHeapAlloc` to implement standard C `free(ptr)`.
     * Thread-safe using atomic lock paired with `MtWaitAddress` / `MtWakeAddress` (`MTOS_WAIT_PRIVATE`, **18A**).
  3. **Static Thread-Local Storage (`PT_TLS`, Decision 27A):**
     * Compute static TLS template offsets and alignment for the main `*.exe` and startup `DT_NEEDED` `*.dll` modules using checked math.
     * Allocate per-thread TLS block + TCB for thread 0 (in `LdrInitializeThunk`) and for newly created threads (via a thread-start trampoline wrapped inside `MtCreateThread`), copying `.tdata` and zero-filling `.tbss`. The block goes at the top of the thread's kernel-allocated stack, so the kernel's unmapping of the stack on exit frees it too.
     * Install the arch thread-pointer register (`FS.base` on `amd64`, `TPIDR_EL0` on `aarch64`) via `MtSetThreadPointer(tp)` (**14A**).
     * Supported static TLS relocation types (`DT_RELA` only):
       * `amd64`: `R_X86_64_TPOFF64`, `R_X86_64_DTPMOD64`, `R_X86_64_DTPOFF64`.
       * `aarch64`: `R_AARCH64_TLS_TPREL64`, `R_AARCH64_TLS_DTPMOD64`, `R_AARCH64_TLS_DTPREL64`.
     * `MtExitThread` invokes the raw kernel exit syscall directly; the kernel switches off the thread stack and frees/unmaps the exited thread's stack and TLS block afterward (a thread never frees its own active stack).
  4. **Constructor / Destructor Arrays & `MtExitProcess` Wrapper (Decision 28A):**
     * Execute `DT_INIT_ARRAY` entries in forward order (dependencies **before** dependents; main executable **last**).
     * `MtExitProcess(exit_code)` runs inside `mtdll-rt`: acquires an atomic once-guard (`EXITING`) to prevent re-entrancy, executes `DT_FINI_ARRAY` in reverse order (main executable **first**; dependencies **last**), and then invokes the raw kernel exit trap (`raw_exit_process(exit_code)`).
     * If `e_entry(info)` returns `ret`, `LdrInitializeThunk` calls `MtExitProcess(ret)`.
  5. **Fatal Abort (`MtAbort`):**
     * `_Noreturn`: writes a bounded diagnostic message (`code` + `reason`) to `startup.stderr_fid` if valid (best-effort, ignoring write errors to prevent recursion), then calls `raw_exit_process(non_zero_code)` directly—**bypassing `DT_FINI_ARRAY` destructors**.

### 4.3 `mtdll-ldr` (`mtdll/ldr`) — User-Mode ELF64 Dynamic Loader

* **Purpose:** Bootstrap every new process (`LdrInitializeThunk`) and serve runtime dynamic library operations (`LdrLoad`, `LdrUnload`, `LdrGetSymbol`).
* **Image Validation (Phdr-Only):**
  * Reuses `#![forbid(unsafe_code)]` `base_rtl::elf64` directly—**ignores section headers (`shdr`)**.
  * Enforces all 10 validation checks from `mtos-design.md` §7.3, including `p_vaddr + p_memsz` overflow, non-overlapping `PT_LOAD` ranges, `DT_RELA` only (reject `DT_REL`, `DT_RELR`, `DT_TEXTREL`), `e_entry` inside `RX` for main `*.exe`, strict $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, and exact `PT_NOTE` (`MT_KIND_EXE` for main image, `MT_KIND_DLL` for libraries; `namesz == 5`).
  * Trusts `PT_NOTE`, never the filename extension.
* **Contiguous Multi-Segment Mapping (Decision 13A):**
  For any loaded `*.dll`:
  1. Compute total page-aligned virtual span `[min_vaddr, max_vaddr)` across all `PT_LOAD` segments (checked math).
  2. Call `MtReserveRange(span_size, 4096, &mut base)`.
  3. Create a section for the image via `MtCreateSection(0, PROT_RW, fid, &mut sec)` (in M1, kernel eagerly `Tread`s into anonymous COW pages).
  4. Map each `PT_LOAD` segment at `desired_addr = base + (p_vaddr - min_vaddr)` using `MtMapView` (initially `RW` only when relocations must write to non-writable data before `RELRO` flip, otherwise final `R`/`RX`/`RW`; zero-fill any `.bss` tail where `p_memsz > p_filesz` inside mapped `RW` pages).
  5. On failure at any step, roll back via `MtUnmapView(base, span_size)`, `MtCloseHandle(sec)`, and `MtClunk(fid)`.
* **`LdrInitializeThunk` Startup Sequence (Exact Order):**
  `mtoskrnl-ps` starts thread 0 of every new process at `mtos.dll!LdrInitializeThunk`, which `mtos.dll` is linked to have as its ELF `e_entry` (`-e LdrInitializeThunk`); the exe's `e_entry` is only called at step 8. Thread 0 starts with `rdi`/`x0` = `&MtStartupInfo` and a hidden second argument `rsi`/`x1` = where the exe's vaddr 0 is mapped:
  1. Store the `MtStartupInfo` pointer in `mtdll-rt` (using direct PC-relative writes, **no GOT or `PT_TLS`**). Verify `info.abi_version == MTOS_API_VERSION` (else `MtAbort(MTOS_ERR_ABI_MISMATCH, ...)`).
  2. Apply `RELATIVE` base relocations for `mtos.dll` (if relocated) and the main `*.exe` image. *(Pre-heap, zero dynamic allocations.)*
  3. Pre-seed `mtos.dll` (pinned) and the main `*.exe` into the fixed bootstrap module registry table so `DT_NEEDED: mtos.dll` resolves to the already-mapped `mtos.dll` without mapping a second copy.
  4. Recursively resolve `DT_NEEDED` names exclusively under `\lib\` (**27A**) via `MtWalk` -> `MtOpen` (read-only) -> `MtReserveRange` -> `MtCreateSection` -> `MtMapView` (**13A**). Reject circular `DT_NEEDED` graphs with `MTOS_ERR_BAD_FORMAT` (**26B**).
  5. Eagerly resolve all `GLOB_DAT` / `JUMP_SLOT` / `64` / static TLS relocations (`DF_BIND_NOW`; no lazy PLT stubs).
  6. Apply final $\text{W} \oplus \text{X}$ protections and `PT_GNU_RELRO` read-only flip via `MtProtectView`.
  7. Initialize static `PT_TLS` + call `MtSetThreadPointer`, initialize the `mtdll-rt` segregated-freelist heap, and run `DT_INIT_ARRAY` constructors (dependencies before executable).
  8. Call `let ret = e_entry(info);` (`MtEntryFn`). When it returns, invoke `MtExitProcess(ret)` (which runs `DT_FINI_ARRAY` in reverse order and traps out).
* **Runtime Dynamic Loading (`LdrLoad`, `LdrUnload`, `LdrGetSymbol`):**
  * **Search Path (27A):** `\lib\` **only** (ASCII case-insensitive on mount prefix per **2A**; reject `\`, `/`, `..`, or NUL in bare DLL names with `MTOS_ERR_INVALID_ARG`). Deduplicate against loaded modules by `DT_SONAME` / canonical name.
  * **Cycle & TLS Safety (26B / 27A):** Track an in-progress loading state per module node; return `MTOS_ERR_BAD_FORMAT` on circular `DT_NEEDED`. Reject `PT_TLS` segments in dynamically `LdrLoad`-ed `*.dll`s in M1 with `MTOS_ERR_UNSUPPORTED`.
  * **Reference Counting & Unloading (26B):** `mtos.dll` is permanently pinned; **`LdrUnload(mtos.dll)` MUST return `MTOS_ERR_BUSY`**. For secondary `*.dll`s, decrement refcount; when zero and no loaded module depends on it, run `DT_FINI_ARRAY` in reverse order and call `MtUnmapView(base, span_size)`.
  * **Symbol Lookup (`LdrGetSymbol`):** Bounds-checked lookup over `DT_SYMTAB` + `DT_STRTAB` + `DT_HASH` / `DT_GNU_HASH`. Return `MTOS_ERR_NOT_FOUND` for absent or undefined symbols.
  * **Concurrency:** Protect the module registry with a futex-backed lock (`MtWaitAddress` / `MtWakeAddress`, `MTOS_WAIT_PRIVATE`).

### 4.4 `mtdll-dll` (`mtdll/dll`) — Composition Root & C ABI Exports

* Builds `cdylib` ELF64 shared library `mtos.dll` (`DT_SONAME = mtos.dll`, zero `DT_NEEDED`, zero `PT_TLS`, `.mtnote` with `namesz = 5`, `MT_KIND_DLL`, `abi_version = 1`).
* Exports every symbol in `mtos.h` (Section 5) with exact `#[unsafe(no_mangle)] pub extern "C"` signatures.
* Validates `MtStr`, `MtBuf`, `MtMutBuf`, and required non-null output pointers before delegating (returning `MTOS_ERR_INVALID_ARG` on violations).
* Any breaking ABI change requires bumping `MTOS_API_VERSION` and `MT_KIND_DLL` `abi_version` together in `base-abi`.

---

## 5. Canonical C ABI Specification (`mtos.h`, `MTOS_API_VERSION = 1`)

### 5.1 Starter `MtStatus` Codes (`base/abi`, `u32`)

| Constant | Value | Meaning |
| :--- | :--- | :--- |
| `MTOS_OK` | `0` | Operation succeeded |
| `MTOS_ERR_INVALID_ARG` | `1` | Invalid parameter, null pointer, `/` in path, reserved device name, or invalid flag |
| `MTOS_ERR_NOT_FOUND` | `2` | Path, mount, module, or symbol not found |
| `MTOS_ERR_NOT_DIR` | `3` | Expected directory (e.g., trailing `\` on non-directory) |
| `MTOS_ERR_IS_DIR` | `4` | Expected file, got directory |
| `MTOS_ERR_ACCESS` | `5` | Permission, capability (`cap_mask`), writable `exe_fid`, or open-mode violation |
| `MTOS_ERR_BUSY` | `6` | Resource in use or pinned (e.g., `LdrUnload(mtos.dll)`) |
| `MTOS_ERR_EXISTS` | `7` | Entry already exists |
| `MTOS_ERR_NO_MEM` | `8` | Out of memory / section allocation failure |
| `MTOS_ERR_IO` | `9` | Underlying I/O or server failure |
| `MTOS_ERR_BROKEN_PIPE` | `10` | Write to pipe whose peer end is closed |
| `MTOS_ERR_TIMEOUT` | `11` | Wait expired before event/wake |
| `MTOS_ERR_CANCELLED` | `12` | Request aborted via `MtFlush` |
| `MTOS_ERR_UNSUPPORTED` | `13` | Unsupported op (e.g., `MTOS_WAIT_SHARED` or `PT_TLS` in `LdrLoad` in M1) |
| `MTOS_ERR_BAD_FORMAT` | `14` | Corrupt ELF64, `RWX`, bad `PT_NOTE`, `DT_REL`, or circular `DT_NEEDED` |
| `MTOS_ERR_ABI_MISMATCH` | `15` | Incompatible `abi_version` or `KDRV_ABI_VERSION` |
| `MTOS_ERR_UNLOADING` | `16` | Target driver is draining during unload |
| `MTOS_ERR_WOULD_BLOCK` | `17` | Non-blocking request cannot complete or completion ring is full (**17A**) |
| `MTOS_ERR_BUFFER_TOO_SMALL` | `18` | Output buffer too small; required byte count written to `*out_len` |

### 5.2 Conventions & Flag Constants

* **Timeouts:** `timeout_ns == 0` = non-blocking poll; `timeout_ns == UINT64_MAX` = wait indefinitely.
* **Namespace inheritance (`ns_flags`):** `MTOS_NS_SHARE = 0`, `MTOS_NS_COPY = 1`, `MTOS_NS_CLEAN = 2`.
* **Capability mask (`cap_mask`, 16A):** `MTOS_CAP_LOAD_DRV = 1 << 0`, `MTOS_CAP_MOUNT = 1 << 1`, `MTOS_CAP_SPAWN = 1 << 2`, `MTOS_CAP_HW_ACCESS = 1 << 3`, `MTOS_CAP_ALL = 0x0F`. Effective child mask = `parent.cap_mask & cap_mask`.
* **Bind mode flags:** `MTOS_BIND_REPLACE = 0`, `MTOS_BIND_BEFORE = 1`, `MTOS_BIND_AFTER = 2`, OR-able with `MTOS_BIND_CREATE = 0x10` (`MCREATE`).
* **Pipe flags:** `MTOS_PIPE_STREAM = 0`, `MTOS_PIPE_MSG = 1`.
* **Futex flags (18A):** `MTOS_WAIT_PRIVATE = 0`, `MTOS_WAIT_SHARED = 1` (reserved).
* **Small ABI rules:** `MtQueryTime` accepts `NULL` for either out-pointer. `MtCreateSection(0, prot, backing_fid, out)` derives size from `Tstat` when `backing_fid != MTOS_INVALID_FID`; anonymous `size == 0` returns `MTOS_ERR_INVALID_ARG`. `MtCreateProcess` borrows `exe_fid` and requires it to be opened read-only. `MtMount` duplicates the channel endpoint internally and leaves `server_fid` open for the caller to clunk.

### 5.3 Canonical `mtos.h` Header (Identical to `mtos-design.md`)

```c
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MTOS_API_VERSION   1u
#define MTOS_INVALID_FID   0xFFFFFFFFu
#define MTOS_NO_TAG        0xFFFFu

#define MTOS_CAP_LOAD_DRV  (1u << 0)
#define MTOS_CAP_MOUNT     (1u << 1)
#define MTOS_CAP_SPAWN     (1u << 2)
#define MTOS_CAP_HW_ACCESS (1u << 3)
#define MTOS_CAP_ALL       0x0000000Fu

#define MTOS_BIND_CREATE   0x10u
#define MTOS_WAIT_PRIVATE  0u
#define MTOS_WAIT_SHARED   1u /* Reserved for cross-process section futexes */

typedef uint32_t MtStatus;   /* 0 = MTOS_OK */
typedef uint32_t MtFid;
typedef uint64_t MtHandle;
typedef uint16_t MtTag;

typedef struct MtStr    { const char* ptr; size_t len; } MtStr;
typedef struct MtBuf    { const uint8_t* ptr; size_t len; } MtBuf;
typedef struct MtMutBuf { uint8_t* ptr; size_t len; } MtMutBuf;

/* 16 bytes aligned in memory; packed 13 bytes on base-proto wire. */
typedef struct MtQid {
    uint8_t  kind;
    uint8_t  _pad[3];
    uint32_t version;
    uint64_t path;
} MtQid;

typedef enum MtBindMode {
    MTOS_BIND_REPLACE = 0,
    MTOS_BIND_BEFORE  = 1,
    MTOS_BIND_AFTER   = 2,
} MtBindMode;

typedef enum MtShutdownMode {
    MTOS_SHUT_READ  = 1,
    MTOS_SHUT_WRITE = 2,
    MTOS_SHUT_BOTH  = 3,
} MtShutdownMode;

#define MTOS_PROT_READ  1u
#define MTOS_PROT_WRITE 2u
#define MTOS_PROT_EXEC  4u /* never together with MTOS_PROT_WRITE */

#define MTOS_OP_READ  1u /* MtCompletion.op */
#define MTOS_OP_WRITE 2u

/* Fixed 32-byte async completion entry returned by MtWaitMany (6A / 17A). */
typedef struct MtCompletion {
    MtTag    tag;
    uint8_t   op;
    uint8_t   flags;
    MtStatus status;
    uint64_t  user_data;
    uint64_t  bytes;
    uint64_t  reserved;
} MtCompletion;

typedef struct MtStartupInfo {
    uint32_t      abi_version;
    uint32_t      flags;
    MtFid        stdin_fid;
    MtFid        stdout_fid;
    MtFid        stderr_fid;
    uint32_t      argc;
    const MtStr* argv;
    MtStr        cwd;
    uint32_t      cap_mask;
    uint32_t      reserved0;
} MtStartupInfo;

typedef int32_t (*MtEntryFn)(const MtStartupInfo* info);

/* Namespace, CWD & I/O */
MtStatus MtBind(MtStr src, MtStr dst, uint32_t mode);
MtStatus MtMount(MtFid server_fid, MtStr dst, uint32_t mode, MtBuf attach_args);
MtStatus MtPostSrv(MtStr name, MtFid server_end);
MtStatus MtWalk(MtStr path, uint32_t flags, MtFid* out_fid, MtQid* out_qid);
MtStatus MtOpen(MtFid fid, uint8_t mode, uint32_t* out_iounit);
MtStatus MtCreate(MtFid dir_fid, MtStr name, uint8_t mode, uint8_t kind,
                    MtFid* out_fid, MtQid* out_qid, uint32_t* out_iounit);
MtStatus MtRead(MtFid fid, uint64_t offset, MtMutBuf out, size_t* out_read);
MtStatus MtWrite(MtFid fid, uint64_t offset, MtBuf in, size_t* out_written);
MtStatus MtStat(MtFid fid, MtMutBuf out_stat, size_t* out_len);
MtStatus MtWstat(MtFid fid, MtBuf in_stat);
MtStatus MtRemove(MtFid fid);
MtStatus MtClunk(MtFid fid);
MtStatus MtPipe(MtFid* out_a, MtFid* out_b, uint32_t flags);
MtStatus MtShutdown(MtFid fid, uint32_t how);
MtStatus MtSetCwd(MtStr path);
MtStatus MtGetCwd(MtMutBuf out, size_t* out_len);

/* Async submission, cancellation & per-thread completion ring (6A / 17A) */
MtStatus MtReadAsync(MtFid fid, uint64_t offset, MtMutBuf out,
                       uint64_t user_data, MtTag* out_tag);
MtStatus MtWriteAsync(MtFid fid, uint64_t offset, MtBuf in,
                        uint64_t user_data, MtTag* out_tag);
MtStatus MtFlush(MtTag old_tag);
MtStatus MtWaitMany(MtCompletion* out_events, uint32_t cap,
                      uint64_t timeout_ns, uint32_t* out_count);

/* Processes, Threads, Handles & Futex Sync (14A / 16A / 18A) */
MtStatus MtCreateProcess(MtFid exe_fid, const MtStartupInfo* startup,
                           uint32_t ns_flags, uint32_t cap_mask,
                           MtHandle* out_proc);
MtStatus MtWaitProcess(MtHandle proc, uint64_t timeout_ns, int32_t* out_exit_code);
_Noreturn void MtExitProcess(int32_t exit_code);
MtStatus MtCreateThread(void (*entry)(void*), void* arg, size_t stack_size,
                          MtHandle* out_thread);
MtStatus MtWaitThread(MtHandle thread, uint64_t timeout_ns, int32_t* out_exit_code);
_Noreturn void MtExitThread(int32_t exit_code);
MtStatus MtCloseHandle(MtHandle handle);
MtStatus MtSetThreadPointer(uintptr_t tp);
MtStatus MtWaitAddress(const volatile uint32_t* addr, uint32_t expected,
                         uint32_t flags, uint64_t timeout_ns);
MtStatus MtWakeAddress(const volatile uint32_t* addr, uint32_t flags,
                         uint32_t max_wake);

/* Memory, Sections & Shared Rings (13A / 14A) */
MtStatus MtReserveRange(size_t len, size_t align, void** out_base);
MtStatus MtCreateSection(uint64_t size, uint32_t prot, MtFid backing_fid,
                           MtHandle* out_section);
MtStatus MtMapView(MtHandle section, uint64_t offset, size_t len,
                     uint32_t prot, void* desired_addr, void** out_addr);
MtStatus MtUnmapView(void* addr, size_t len);
MtStatus MtProtectView(void* addr, size_t len, uint32_t prot);
MtStatus MtMapRing(uint64_t section_id, uint32_t flags,
                     void** out_addr, size_t* out_len);

/* Time, Entropy & Dynamic Kernel Drivers (9C) */
MtStatus MtQueryTime(uint64_t* out_mono_ns, uint64_t* out_unix_ns);
MtStatus MtGetRandom(MtMutBuf out);
MtStatus MtLoadDriver(MtFid sys_fid, MtBuf cfg, MtBuf ports, uint32_t* out_driver_id);
MtStatus MtUnloadDriver(uint32_t driver_id, uint32_t flags);

/* Ring 3 driver hardware access: MTOS_CAP_HW_ACCESS, non-DMA-isolated (32A) */
MtStatus MtMapDevice(uint64_t phys, size_t len, void** out_addr);
MtStatus MtAllocDma(size_t len, uint64_t max_phys, void** out_addr, uint64_t* out_phys);
MtStatus MtSyncDma(void* addr, size_t len, uint32_t to_device);

/* User-Mode Loader (Ldr*) & Minimal CRT Runtime (26B / 27A / 28A / 29A) */
void      LdrInitializeThunk(const MtStartupInfo* info);
MtStatus LdrLoad(MtStr name, MtHandle* out_module);
MtStatus LdrUnload(MtHandle module);
MtStatus LdrGetSymbol(MtHandle module, MtStr symbol, void** out_addr);

void*     MtHeapAlloc(size_t size, size_t align);
void*     MtHeapRealloc(void* ptr, size_t old_size, size_t new_size, size_t align);
void      MtHeapFree(void* ptr, size_t size, size_t align);
const MtStartupInfo* MtGetStartupInfo(void);
_Noreturn void MtAbort(MtStatus code, MtStr reason);

#ifdef __cplusplus
}
#endif
```

### 5.4 Export Implementation Routing

| API Group | Exported Functions | Implemented By | Kernel Syscall Trap? |
| :--- | :--- | :--- | :--- |
| **Namespace, CWD & I/O** | `MtBind`, `MtMount`, `MtPostSrv`, `MtWalk`, `MtOpen`, `MtCreate`, `MtRead`, `MtWrite`, `MtStat`, `MtWstat`, `MtRemove`, `MtClunk`, `MtPipe`, `MtShutdown`, `MtSetCwd`, `MtGetCwd` | `mtdll-dll` -> `mtdll-sys` | Yes |
| **Async & Completion (6A / 17A)** | `MtReadAsync`, `MtWriteAsync`, `MtFlush`, `MtWaitMany` | `mtdll-dll` -> `mtdll-sys` | Yes |
| **Processes, Threads & Futex** | `MtCreateProcess`, `MtWaitProcess`, `MtCreateThread`, `MtWaitThread`, `MtExitThread`, `MtCloseHandle`, `MtSetThreadPointer`, `MtWaitAddress`, `MtWakeAddress` | `mtdll-dll` -> `mtdll-sys` *(+ TLS setup in `mtdll-rt` for `MtCreateThread`)* | Yes |
| **Exit Wrapper (28A)** | `MtExitProcess` | `mtdll-dll` -> `mtdll-rt` -> `raw_exit_process` | Runs `DT_FINI_ARRAY`, then raw trap |
| **Memory, Sections & Rings** | `MtReserveRange`, `MtCreateSection`, `MtMapView`, `MtUnmapView`, `MtProtectView`, `MtMapRing` | `mtdll-dll` -> `mtdll-sys` | Yes |
| **Time, Entropy & Drivers** | `MtQueryTime`, `MtGetRandom`, `MtLoadDriver`, `MtUnloadDriver` | `mtdll-dll` -> `mtdll-sys` | Yes |
| **Ring 3 Hardware Access (32A)** | `MtMapDevice`, `MtAllocDma`, `MtSyncDma` | `mtdll-dll` -> `mtdll-sys` | Yes |
| **Dynamic Loader (`Ldr*`)** | `LdrInitializeThunk`, `LdrLoad`, `LdrUnload`, `LdrGetSymbol` | `mtdll-dll` -> `mtdll-ldr` | User mode (calls `MtWalk`/`Open`/`ReserveRange`/`CreateSection`/`MapView`/`ProtectView`) |
| **Minimal CRT & Heap (29A)** | `MtHeapAlloc`, `MtHeapRealloc`, `MtHeapFree`, `MtGetStartupInfo`, `MtAbort` | `mtdll-dll` -> `mtdll-rt` | User mode (slab arenas via `MtCreateSection`/`MapView`; `MtAbort` calls `MtWrite` + `raw_exit_process`) |

---

## 6. Ecosystem Boundaries (Callers of `mtos.dll`)

* **`sdk/std` (`sdk-std`, M1):** Safe `#![no_std]` Rust wrapper over `mtos.dll` (RAII `MtFid`/`MtHandle`, typed I/O, pipelines, `GlobalAlloc` over `(ptr, size, align)`). Depends internally on `base-abi` and links `mtos.dll` dynamically.
* **`sdk/udrv` (`sdk-udrv`, M2):** Ring 3 driver server loop (publishing via `MtPipe` + `MtPostSrv`, **15A**) & BAR/IRQ/DMA helpers layered on `sdk-std` + `base-proto` + `base-ring`, running inside `MTOS_NS_CLEAN` sandboxes with explicit `cap_mask` (**16A**, **32A**).
* **`sdk/crt` (`sdk-crt`, M3):** Optional C runtime shim targeting `mtos.dll` directly (adds malloc size headers for standard `free(ptr)` per **29A**).
* **Rust `library/std` PAL (`pal::mtos`, M3 — Decision 8A Phase 2):** Upstream Rust standard library platform abstraction targeting `mtos.dll` exclusively.

---

## 7. Error Handling & Edge-Case Requirements

* **Bootstrap Failures:** Malformed `MtStartupInfo` (wrong `abi_version`), corrupt `*.exe`/`*.dll` headers, circular `DT_NEEDED`, or missing `\lib\` dependencies during `LdrInitializeThunk` invoke `MtAbort` with `MTOS_ERR_ABI_MISMATCH`, `MTOS_ERR_BAD_FORMAT`, or `MTOS_ERR_NOT_FOUND`.
* **Runtime `Ldr*` Failures:** Errors during `LdrLoad`, `LdrUnload`, or `LdrGetSymbol` return `MtStatus` cleanly with full rollback (`MtUnmapView`, `MtCloseHandle`, `MtClunk`).
* **Partial Read/Write & Cancellation:** `MtRead`/`MtWrite` return `MTOS_OK` with `0` bytes read for EOF; async requests cancelled via `MtFlush` settle cleanly in `MtWaitMany` before `Rflush` completes (**20A**).
* **No Path Parsing in `mtos.dll`:** `mtos.dll` never interprets `\` or drive letters (`A:`–`Z:`); it validates non-null bounds and rejects interior NUL bytes before handing `MtStr` to `mtoskrnl-ns` (**2A**).

---

## 8. Verification Gates & Milestone Alignment

Matches `mtos_roadmap.md`:
* `cargo xtask check-deps`: Verifies `mtdll-sys` -> `mtdll-rt` -> `mtdll-ldr` -> `mtdll-dll` edges, zero `base/bootabi` import, and zero third-party deps.
* `cargo xtask check-safety`: Verifies `SAFETY.md` and required `unsafe` deny lints across all four `mtdll/*` crates.
* `cargo xtask check-elf`: Asserts `mtos.dll` passes `base_rtl::elf64`, `-z separate-code`, strict $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, `PT_GNU_RELRO`, `PT_NOTE` (`namesz = 5`, `MT_KIND_DLL`), `DT_SONAME = mtos.dll`, zero `DT_NEEDED`, zero `PT_TLS`, and that `sm.exe`/`cmd.exe` link **only `mtos.dll`**.
* `cargo xtask check-aarch64`: Compile-checks `mtos.dll` (`aarch64-unknown-mtos`) on every change (**11A**).
* `cargo xtask test-qemu`: Exercises `LdrInitializeThunk`, slab heap, `MtReserveRange`/`MtMapView`, `MtPipe`, `MtCreateProcess`, `MtWaitProcess`, `MtSetCwd`/`MtGetCwd`, and `cmd.exe` end-to-end under QEMU/OVMF.
