# MT-DOS `dos.dll` (`dosdll/`) Design & Requirements Specification

| Field | Value |
| :--- | :--- |
| **Runtime Binary** | `dos.dll` (built from `dosdll/dll`, crate `dosdll-dll`) |
| **Source Crates** | `dosdll-sys` · `dosdll-rt` · `dosdll-ldr` · `dosdll-dll` |
| **Binary Format & Privilege** | ELF64 `ET_DYN` (`.dll` extension, `MT_KIND_DLL`), Ring 3 (`amd64`) / EL0 (`aarch64`) |
| **Language & Safety** | Rust `#![no_std]`, zero external crates, minimal audited `unsafe` (`SAFETY.md`) |
| **ABI Version** | `DOS_API_VERSION = 1` (`dos.h`, `extern "C"` ABI) |
| **Runtime Dependencies** | **None** (`dos.dll` MUST have zero `DT_NEEDED` entries) |
| **Primary Targets** | `amd64` QEMU/OVMF (**M1**) · `aarch64` CI compile (**M1**) & Pi 4 / 400 (**M2**) |
| **Document Version** | 1.1 (Reconciled with Decisions `13A`–`33A` / `22B`) |

**Companion Documents:**
* **Overall philosophy, constraints, DAG, ELF64 & `base-proto`:** `mtdos-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `doskrnl-design.md`
* **Ordered slices, verification gates & Milestones 1–3:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Purpose, Role & Design Philosophy

`dos.dll` (`dosdll/`) is the **sole Ring 3 system runtime library** required by every native MT-DOS program (`*.exe`) and Ring 3 driver server (`udrv-*.exe`). It is the single boundary between user space and `doskrnl.exe` (`doskrnl/ex`), fulfilling the combined role of syscall gateway, dynamic loader (`Ldr*`), minimal segregated-freelist heap/startup runtime, and canonical C ABI (`dos.h`).

Core design principles:

1. **One Runtime Library (Decision 8A & Rule 10):** Regular `main()` programs, `sdk-std`, optional C runtimes (`sdk/crt`), and the future Rust `library/std` PAL (`pal::mtdos`) MUST link **only `dos.dll`**. MT-DOS explicitly rejects multi-DLL runtime webs (`kernel32.dll`, `msvcrt.dll`, `ntdll.dll`).
2. **Kernel-Cached, Always-Mapped Entry:** `doskrnl-mm` caches a read-only/RX section of `C:\DOS\Library\dos.dll` during Phase 1 boot and maps it copy-on-write into every new process. `PT_INTERP` is unused; `doskrnl-ps` starts thread 0 of every process directly at `dos.dll!LdrInitializeThunk`—not at the executable's `e_entry`.
3. **Strict Isolation of Trap Stubs:** `dosdll-sys` is the **only** user-mode component allowed to contain architecture-specific syscall trap assembly (`amd64` / `aarch64`). Applications and SDKs never emit raw trap instructions or depend on kernel trap numbering directly.
4. **Eager, Hardened Dynamic Loading:** `dosdll-ldr` parses ELF64 **program headers (`phdr`) only** (ignoring `shdr`), reserves contiguous virtual spans via `DosReserveRange` (**13A**), resolves all `DT_NEEDED` dependencies exclusively from `\lib\` (**27A**) eagerly (`DF_BIND_NOW`, no lazy PLT stubs), applies `PT_GNU_RELRO`, and enforces strict $\text{W} \oplus \text{X}$ before any executable constructor or `e_entry` runs.
5. **Minimal, Safe C ABI Surface:** `dos.dll` exposes flat `extern "C"` functions returning `DosStatus` (`u32`, `0 = DOS_OK`) and handles raw buffer/pointer validation with checked arithmetic. Higher-level ergonomics (RAII `DosFid`, Rust slices, `Result`) live above `dos.dll` in `sdk/std` (`sdk-std`).

### 1.1 Out of Scope for `dos.dll`

* Naming or emulating legacy Windows libraries (`ntdll.dll`, `kernel32.dll`, `msvcrt.dll`) or `Nt*` syscall names.
* Win32, POSIX, or OS/2 compatibility layers, POSIX `/` root paths, NT UNC paths, or BSD socket APIs.
* Parsing TOML or configuration files (**3A** — strictly inside `sm.exe`).
* Lazy PLT symbol binding (forbidden in favor of `-z now` / `DF_BIND_NOW`).
* Circular `DT_NEEDED` dependency resolution (rejected with `DOS_ERR_BAD_FORMAT` per **26B**).
* Side-by-side exe-directory DLL fallback or dynamic TLS (`DTV`, `__tls_get_addr`, `R_AARCH64_TLSDESC`) in runtime `LdrLoad` DLLs in M1 (**27A**).
* Multi-user identity/security token APIs, Registry APIs, COM/RPC, or GUI/windowing APIs (`sdk/draw` in M3).
* Owning full language standard libraries (`sdk-std`, `sdk/crt`, and `pal::mtdos` live outside `dosdll/`).

---

## 2. Hard Constraints, Acyclic DAG & `unsafe` Governance

All global rules from `mtdos-design.md` apply, plus these `dosdll/`-specific rules:

### 2.1 `dosdll/` Crate Dependency Matrix

| Layer | Crate | Path | Allowed Internal Dependencies | External Deps | `unsafe` Policy |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **DLL** | `dosdll-sys` | `dosdll/sys` | `base-abi` | Zero | Minimal audited (asm trap stubs, `SAFETY.md`) |
| **DLL** | `dosdll-rt` | `dosdll/rt` | `dosdll-sys`, `base-rtl`, `base-abi` | Zero | Minimal audited (`SAFETY.md`) |
| **DLL** | `dosdll-ldr` | `dosdll/ldr` | `dosdll-sys`, `dosdll-rt`, `base-rtl`, `base-abi` | Zero | Minimal audited (`SAFETY.md`) |
| **DLL** | `dosdll-dll` | `dosdll/dll` | `dosdll-ldr`, `dosdll-rt`, `dosdll-sys`, `base-abi` | Zero | Minimal audited (C exports, `SAFETY.md`) |

*Rules:*
* **MUST** maintain strict upward layering: `base-abi` -> `dosdll-sys` -> `dosdll-rt` -> `dosdll-ldr` -> `dosdll-dll`. **No** cyclic imports.
* **MUST NOT** depend on any `doskrnl/*`, `base/bootabi`, `boot/*`, `sdk/*`, or `drv/*` crate.
* **MUST** declare `#![no_std]` in all four crates (no dynamic allocation before `dosdll-rt` heap init).
* **MUST** keep zero third-party `crates.io` dependencies across all of `dosdll/`.
* **MUST** NOT contain `PT_TLS` or rely on GOT/static-pointer accesses inside `dosdll-*` code executed before bootstrap Step 2 finishes relocating `dos.dll`.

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
3. **`SAFETY.md`** in the crate root (`dosdll/{sys,rt,ldr,dll}/SAFETY.md`) detailing: (a) why `unsafe` is unavoidable, (b) exact modules allowed to use `unsafe`, and (c) invariants governing pointer reconstruction, alignment, `DosBuf`/`DosMutBuf` bounds, $\text{W} \oplus \text{X}$ transitions, TLS pointers, and heap metadata.

### 2.3 Security & Arithmetic Requirements

1. **Checked Arithmetic:** Every pointer-plus-length check, ELF64 header/phdr/relocation/TLS calculation, heap size/alignment rounding, and buffer copy MUST use `checked_add`, `checked_mul`, and `checked_sub`.
2. **Checked Slice Reconstruction:** At the `extern "C"` boundary in `dosdll-dll`, reconstruct slices from `DosStr`, `DosBuf`, and `DosMutBuf` only after validating:
   * If `len == 0`, return an empty slice without dereferencing `ptr`.
   * If `len > 0`, `ptr` MUST be non-null, `len <= isize::MAX`, and `ptr as usize + len` must not overflow.
   * For `DosStr`, validate UTF-8 where contractually required; reject interior NUL bytes (`\0`) for paths and module/symbol names.
3. **No Unwinding Across C ABI:** Use `"panic-strategy": "abort"` and route fatal unrecoverable errors through `DosAbort`.
4. **No Path Lookups in Binary Load Syscalls:** `dosdll-ldr` opens `*.dll` files via `DosWalk` -> `DosOpen` (read-only) and passes the open `DosFid` into `DosCreateSection` (never a path string).
5. **Naming Rule (Rule 13):** Exported syscalls use `Dos<Action>`, errors use `DosStatus`, and loader APIs use `Ldr*`. Never emit `Nt*` or `ntdll.dll` names.

---

## 3. Repository Structure & Build/Link Contract

### 3.1 Canonical Directory Layout

```text
dosdll/                         # Sole runtime library -> dos.dll
  sys/                          # Crate: dosdll-sys
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Safe/typed wrappers over raw trap invocations
      arch/
        amd64.rs                # amd64 Ring 3 syscall trap stub
        aarch64.rs              # aarch64 EL0 svc #0 trap stub
  rt/                           # Crate: dosdll-rt
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Runtime init state, DosStartupInfo, DosExitProcess, DosAbort
      heap.rs                   # Segregated-freelist/slab arena (29A) + futex lock
      tls.rs                    # Static PT_TLS layout, TCB / DosSetThreadPointer
      arrays.rs                 # DT_INIT_ARRAY / DT_FINI_ARRAY invocation helpers
  ldr/                          # Crate: dosdll-ldr
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # LdrInitializeThunk, LdrLoad, LdrUnload, LdrGetSymbol
      elf.rs                    # base_rtl::elf64 consumer, DT_NEEDED, PT_DYNAMIC parsing
      reloc.rs                  # DT_RELA: RELATIVE, GLOB_DAT, JUMP_SLOT, 64, static TLS
      registry.rs               # Loaded module graph (pre-seeded dos.dll), refcounts, symtab
  dll/                          # Crate: dosdll-dll (cdylib -> dos.dll)
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                    # Composition root exporting dos.h C ABI & .mtnote PT_NOTE
```

### 3.2 ELF64 Container & Linker Contract (`tgt/dll.ld`)

| Property | `dos.dll` | Secondary `*.dll` | `*.exe` (loaded alongside `dos.dll`) |
| :--- | :--- | :--- | :--- |
| **Container** | ELF64 `ET_DYN`, LE | ELF64 `ET_DYN`, LE | ELF64 `ET_DYN`, LE |
| **`e_machine`** | `62` (`amd64`) / `183` (`aarch64`) | Same | Same |
| **`DT_NEEDED`** | **FORBIDDEN (zero entries)** | Allowed (e.g., `dos.dll`) | Allowed (e.g., `dos.dll`) |
| **`DT_SONAME`** | Exact `dos.dll` (**no `lib*.so`**) | Exact DOS name (e.g., `foo.dll`) | None |
| **`PT_INTERP`** | Unused | Unused | Unused |
| **`PT_NOTE` (`"MT-DOS\0"`, `namesz=7`)** | `MT_KIND_DLL` (`0x4D54_0002`), `abi_version = 1` | `MT_KIND_DLL` (`0x4D54_0002`), `abi_version = 1` | `MT_KIND_EXE` (`0x4D54_0001`), `abi_version = 1` |
| **Relocations** | `DT_RELA`, `RELATIVE` only | `DT_RELA`: `RELATIVE`, `GLOB_DAT`, `JUMP_SLOT`, `64`, static TLS (startup deps only) | Same as startup `*.dll` |
| **`PT_TLS`** | **FORBIDDEN** (bootstrap safety) | Startup deps OK; **FORBIDDEN** in `LdrLoad` (M1, **27A**) | Allowed |
| **`DT_INIT_ARRAY`** | Allowed (runs post-bootstrap) | Allowed | Allowed |
| **`PT_GNU_RELRO`** | **Required** (`-z now -z relro`) | **Required** (`-z now -z relro`) | **Required** (`-z now -z relro`) |
| **Stack (`PT_GNU_STACK`)** | Non-executable (`PF_X == 0`) | Non-executable (`PF_X == 0`) | Non-executable (`PF_X == 0`) |
| **Memory Protection** | Strict $\text{W} \oplus \text{X}$ (`-z separate-code`) | Strict $\text{W} \oplus \text{X}$ | Strict $\text{W} \oplus \text{X}$ |

**Required Target & Linker Flags (`tgt/`):** `"relocation-model": "pic"`, `-z separate-code`, `-z max-page-size=4096`, `-z noexecstack`, `-z now`, `-z relro`. Installed canonically at `C:\DOS\Library\dos.dll` (bound to `\lib\dos.dll` during kernel Phase 1).

---

## 4. Sub-Crate Design & Functional Requirements

### 4.1 `dosdll-sys` (`dosdll/sys`) — Syscall Trap Layer

* **Purpose:** Translate typed calls from `dosdll-rt`, `dosdll-ldr`, and `dosdll-dll` into Ring 3 -> Ring 0 / EL0 -> EL1 kernel traps using syscall IDs defined solely in `base-abi`.
* **Architecture Isolation:**
  * `arch/amd64.rs`: `syscall` instruction preserving callee-saved registers and clobbers per trap ABI.
  * `arch/aarch64.rs`: `svc #0` preserving callee-saved registers.
  * Exact register assignments for syscall ID, arguments, and `DosStatus` return MUST stay synchronized between `dosdll/sys/src/arch/*` and `doskrnl/hal/cpu/*` (`SyscallHandler` dispatch). `amd64`: `rax` = `DOS_SYS_*`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`, `DosStatus` back in `rax`; `rcx`/`r11` are clobbered.
  * Each `DosStr`/`DosBuf`/`DosMutBuf` takes two argument registers (pointer, length). A call needing more than six words passes a single pointer to a packed argument struct instead: today only `DOS_SYS_CREATE`, with `DosCreateArgs { dir_fid: u32, mode: u8, kind: u8, _pad: u16, name: DosStr, out_fid, out_qid, out_iounit }` (`base-abi`).
* **Requirements:**
  * Convert raw trap return codes strictly into `DosStatus`.
  * Pass `DosStr`/`DosBuf`/`DosMutBuf` as explicit `(ptr, len)` pairs—never rely on implicit NUL-terminated C strings.
  * Support full `DOS_API_VERSION = 1` surface (**14A**), including `DosWaitProcess`, `DosWaitThread`, `DosCloseHandle`, `DosSetCwd`/`DosGetCwd`, `DosWstat`, `DosMapRing`, `DosSetThreadPointer`, `DosPostSrv`, `DosReserveRange`, `desired_addr` on `DosMapView`, `len` on `DosUnmapView`, and `cap_mask` on `DosCreateProcess`.
  * Expose internal raw `raw_exit_process(code)` trap used by `dosdll-rt::exit_process` and `dosdll-rt::abort` (**28A**).

### 4.2 `dosdll-rt` (`dosdll/rt`) — Minimal Native Runtime

* **Purpose:** Provide process-local startup state, the segregated-freelist/slab heap allocator, static TLS helpers, constructor/destructor execution, cooperative exit wrapper, and fatal abort handling—zero external CRT required.
* **Requirements:**
  1. **Startup Info Storage:** Store the immutable `DosStartupInfo` pointer (already deep-copied and rebased into child space by `doskrnl-ps`) received by `LdrInitializeThunk` and expose it via `DosGetStartupInfo()`.
  2. **Native Segregated-Freelist / Slab Heap (Decision 29A):**
     * Backed by 64 KiB–1 MiB anonymous kernel memory sections (`DosCreateSection(chunk, RW, DOS_INVALID_FID, &sec)` + `DosMapView(..., NULL, ...)` / `DosUnmapView(addr, len)`)—never one syscall per allocation and no POSIX `brk`/`sbrk`/`mmap`.
     * Maintain power-of-two size classes (e.g., 16 B through 32 KiB) in segregated freelists carved from arenas; oversized requests (> 32 KiB) map dedicated rounded-page sections directly and return them on free.
     * Validate `align` (non-zero power of two) and guard all size rounding with checked arithmetic.
     * Predictable edge cases: `DosHeapAlloc(0, align)` returns a unique aligned non-null sentinel (or null consistently documented; use non-null dangling aligned pointer matching Rust `GlobalAlloc` contract or return `NULL` only for OOM—standardize on aligned non-null sentinel for `size == 0` when `align` valid, no-op on `DosHeapFree(sentinel_or_null, 0, align)`). `DosHeapRealloc(NULL, 0, new_size, align)` behaves like `DosHeapAlloc(new_size, align)`; `DosHeapRealloc(ptr, old_size, 0, align)` frees `ptr` and returns the zero-size sentinel/`NULL`; otherwise copies `min(old_size, new_size)` bytes and frees `ptr` only after the new allocation succeeds (null on OOM without corrupting old block).
     * Keep explicit `(ptr, size, align)` ABI for `sdk-std`; `sdk/crt` layers malloc size headers above `DosHeapAlloc` to implement standard C `free(ptr)`.
     * Thread-safe using atomic lock paired with `DosWaitAddress` / `DosWakeAddress` (`DOS_WAIT_PRIVATE`, **18A**).
  3. **Static Thread-Local Storage (`PT_TLS`, Decision 27A):**
     * Compute static TLS template offsets and alignment for the main `*.exe` and startup `DT_NEEDED` `*.dll` modules using checked math.
     * Allocate per-thread TLS block + TCB for thread 0 (in `LdrInitializeThunk`) and for newly created threads (via a thread-start trampoline wrapped inside `DosCreateThread`), copying `.tdata` and zero-filling `.tbss`. The block goes at the top of the thread's kernel-allocated stack, so the kernel's unmapping of the stack on exit frees it too.
     * Install the arch thread-pointer register (`FS.base` on `amd64`, `TPIDR_EL0` on `aarch64`) via `DosSetThreadPointer(tp)` (**14A**).
     * Supported static TLS relocation types (`DT_RELA` only):
       * `amd64`: `R_X86_64_TPOFF64`, `R_X86_64_DTPMOD64`, `R_X86_64_DTPOFF64`.
       * `aarch64`: `R_AARCH64_TLS_TPREL64`, `R_AARCH64_TLS_DTPMOD64`, `R_AARCH64_TLS_DTPREL64`.
     * `DosExitThread` invokes the raw kernel exit syscall directly; the kernel switches off the thread stack and frees/unmaps the exited thread's stack and TLS block afterward (a thread never frees its own active stack).
  4. **Constructor / Destructor Arrays & `DosExitProcess` Wrapper (Decision 28A):**
     * Execute `DT_INIT_ARRAY` entries in forward order (dependencies **before** dependents; main executable **last**).
     * `DosExitProcess(exit_code)` runs inside `dosdll-rt`: acquires an atomic once-guard (`EXITING`) to prevent re-entrancy, executes `DT_FINI_ARRAY` in reverse order (main executable **first**; dependencies **last**), and then invokes the raw kernel exit trap (`raw_exit_process(exit_code)`).
     * If `e_entry(info)` returns `ret`, `LdrInitializeThunk` calls `DosExitProcess(ret)`.
  5. **Fatal Abort (`DosAbort`):**
     * `_Noreturn`: writes a bounded diagnostic message (`code` + `reason`) to `startup.stderr_fid` if valid (best-effort, ignoring write errors to prevent recursion), then calls `raw_exit_process(non_zero_code)` directly—**bypassing `DT_FINI_ARRAY` destructors**.

### 4.3 `dosdll-ldr` (`dosdll/ldr`) — User-Mode ELF64 Dynamic Loader

* **Purpose:** Bootstrap every new process (`LdrInitializeThunk`) and serve runtime dynamic library operations (`LdrLoad`, `LdrUnload`, `LdrGetSymbol`).
* **Image Validation (Phdr-Only):**
  * Reuses `#![forbid(unsafe_code)]` `base_rtl::elf64` directly—**ignores section headers (`shdr`)**.
  * Enforces all 10 validation checks from `mtdos-design.md` §7.3, including `p_vaddr + p_memsz` overflow, non-overlapping `PT_LOAD` ranges, `DT_RELA` only (reject `DT_REL`, `DT_RELR`, `DT_TEXTREL`), `e_entry` inside `RX` for main `*.exe`, strict $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, and exact `PT_NOTE` (`MT_KIND_EXE` for main image, `MT_KIND_DLL` for libraries; `namesz == 7`).
  * Trusts `PT_NOTE`, never the filename extension.
* **Contiguous Multi-Segment Mapping (Decision 13A):**
  For any loaded `*.dll`:
  1. Compute total page-aligned virtual span `[min_vaddr, max_vaddr)` across all `PT_LOAD` segments (checked math).
  2. Call `DosReserveRange(span_size, 4096, &mut base)`.
  3. Create a section for the image via `DosCreateSection(0, PROT_RW, fid, &mut sec)` (in M1, kernel eagerly `Tread`s into anonymous COW pages).
  4. Map each `PT_LOAD` segment at `desired_addr = base + (p_vaddr - min_vaddr)` using `DosMapView` (initially `RW` only when relocations must write to non-writable data before `RELRO` flip, otherwise final `R`/`RX`/`RW`; zero-fill any `.bss` tail where `p_memsz > p_filesz` inside mapped `RW` pages).
  5. On failure at any step, roll back via `DosUnmapView(base, span_size)`, `DosCloseHandle(sec)`, and `DosClunk(fid)`.
* **`LdrInitializeThunk` Startup Sequence (Exact Order):**
  `doskrnl-ps` starts thread 0 of every new process at `dos.dll!LdrInitializeThunk`, which `dos.dll` is linked to have as its ELF `e_entry` (`-e LdrInitializeThunk`); the exe's `e_entry` is only called at step 8. Thread 0 starts with `rdi`/`x0` = `&DosStartupInfo` and a hidden second argument `rsi`/`x1` = where the exe's vaddr 0 is mapped:
  1. Store the `DosStartupInfo` pointer in `dosdll-rt` (using direct PC-relative writes, **no GOT or `PT_TLS`**). Verify `info.abi_version == DOS_API_VERSION` (else `DosAbort(DOS_ERR_ABI_MISMATCH, ...)`).
  2. Apply `RELATIVE` base relocations for `dos.dll` (if relocated) and the main `*.exe` image. *(Pre-heap, zero dynamic allocations.)*
  3. Pre-seed `dos.dll` (pinned) and the main `*.exe` into the fixed bootstrap module registry table so `DT_NEEDED: dos.dll` resolves to the already-mapped `dos.dll` without mapping a second copy.
  4. Recursively resolve `DT_NEEDED` names exclusively under `\lib\` (**27A**) via `DosWalk` -> `DosOpen` (read-only) -> `DosReserveRange` -> `DosCreateSection` -> `DosMapView` (**13A**). Reject circular `DT_NEEDED` graphs with `DOS_ERR_BAD_FORMAT` (**26B**).
  5. Eagerly resolve all `GLOB_DAT` / `JUMP_SLOT` / `64` / static TLS relocations (`DF_BIND_NOW`; no lazy PLT stubs).
  6. Apply final $\text{W} \oplus \text{X}$ protections and `PT_GNU_RELRO` read-only flip via `DosProtectView`.
  7. Initialize static `PT_TLS` + call `DosSetThreadPointer`, initialize the `dosdll-rt` segregated-freelist heap, and run `DT_INIT_ARRAY` constructors (dependencies before executable).
  8. Call `let ret = e_entry(info);` (`DosEntryFn`). When it returns, invoke `DosExitProcess(ret)` (which runs `DT_FINI_ARRAY` in reverse order and traps out).
* **Runtime Dynamic Loading (`LdrLoad`, `LdrUnload`, `LdrGetSymbol`):**
  * **Search Path (27A):** `\lib\` **only** (ASCII case-insensitive on mount prefix per **2A**; reject `\`, `/`, `..`, or NUL in bare DLL names with `DOS_ERR_INVALID_ARG`). Deduplicate against loaded modules by `DT_SONAME` / canonical name.
  * **Cycle & TLS Safety (26B / 27A):** Track an in-progress loading state per module node; return `DOS_ERR_BAD_FORMAT` on circular `DT_NEEDED`. Reject `PT_TLS` segments in dynamically `LdrLoad`-ed `*.dll`s in M1 with `DOS_ERR_UNSUPPORTED`.
  * **Reference Counting & Unloading (26B):** `dos.dll` is permanently pinned; **`LdrUnload(dos.dll)` MUST return `DOS_ERR_BUSY`**. For secondary `*.dll`s, decrement refcount; when zero and no loaded module depends on it, run `DT_FINI_ARRAY` in reverse order and call `DosUnmapView(base, span_size)`.
  * **Symbol Lookup (`LdrGetSymbol`):** Bounds-checked lookup over `DT_SYMTAB` + `DT_STRTAB` + `DT_HASH` / `DT_GNU_HASH`. Return `DOS_ERR_NOT_FOUND` for absent or undefined symbols.
  * **Concurrency:** Protect the module registry with a futex-backed lock (`DosWaitAddress` / `DosWakeAddress`, `DOS_WAIT_PRIVATE`).

### 4.4 `dosdll-dll` (`dosdll/dll`) — Composition Root & C ABI Exports

* Builds `cdylib` ELF64 shared library `dos.dll` (`DT_SONAME = dos.dll`, zero `DT_NEEDED`, zero `PT_TLS`, `.mtnote` with `namesz = 7`, `MT_KIND_DLL`, `abi_version = 1`).
* Exports every symbol in `dos.h` (Section 5) with exact `#[unsafe(no_mangle)] pub extern "C"` signatures.
* Validates `DosStr`, `DosBuf`, `DosMutBuf`, and required non-null output pointers before delegating (returning `DOS_ERR_INVALID_ARG` on violations).
* Any breaking ABI change requires bumping `DOS_API_VERSION` and `MT_KIND_DLL` `abi_version` together in `base-abi`.

---

## 5. Canonical C ABI Specification (`dos.h`, `DOS_API_VERSION = 1`)

### 5.1 Starter `DosStatus` Codes (`base/abi`, `u32`)

| Constant | Value | Meaning |
| :--- | :--- | :--- |
| `DOS_OK` | `0` | Operation succeeded |
| `DOS_ERR_INVALID_ARG` | `1` | Invalid parameter, null pointer, `/` in path, reserved DOS name, or invalid flag |
| `DOS_ERR_NOT_FOUND` | `2` | Path, mount, module, or symbol not found |
| `DOS_ERR_NOT_DIR` | `3` | Expected directory (e.g., trailing `\` on non-directory) |
| `DOS_ERR_IS_DIR` | `4` | Expected file, got directory |
| `DOS_ERR_ACCESS` | `5` | Permission, capability (`cap_mask`), writable `exe_fid`, or open-mode violation |
| `DOS_ERR_BUSY` | `6` | Resource in use or pinned (e.g., `LdrUnload(dos.dll)`) |
| `DOS_ERR_EXISTS` | `7` | Entry already exists |
| `DOS_ERR_NO_MEM` | `8` | Out of memory / section allocation failure |
| `DOS_ERR_IO` | `9` | Underlying I/O or server failure |
| `DOS_ERR_BROKEN_PIPE` | `10` | Write to pipe whose peer end is closed |
| `DOS_ERR_TIMEOUT` | `11` | Wait expired before event/wake |
| `DOS_ERR_CANCELLED` | `12` | Request aborted via `DosFlush` |
| `DOS_ERR_UNSUPPORTED` | `13` | Unsupported op (e.g., `DOS_WAIT_SHARED` or `PT_TLS` in `LdrLoad` in M1) |
| `DOS_ERR_BAD_FORMAT` | `14` | Corrupt ELF64, `RWX`, bad `PT_NOTE`, `DT_REL`, or circular `DT_NEEDED` |
| `DOS_ERR_ABI_MISMATCH` | `15` | Incompatible `abi_version` or `KDRV_ABI_VERSION` |
| `DOS_ERR_UNLOADING` | `16` | Target driver is draining during unload |
| `DOS_ERR_WOULD_BLOCK` | `17` | Non-blocking request cannot complete or completion ring is full (**17A**) |
| `DOS_ERR_BUFFER_TOO_SMALL` | `18` | Output buffer too small; required byte count written to `*out_len` |

### 5.2 Conventions & Flag Constants

* **Timeouts:** `timeout_ns == 0` = non-blocking poll; `timeout_ns == UINT64_MAX` = wait indefinitely.
* **Namespace inheritance (`ns_flags`):** `DOS_NS_SHARE = 0`, `DOS_NS_COPY = 1`, `DOS_NS_CLEAN = 2`.
* **Capability mask (`cap_mask`, 16A):** `DOS_CAP_LOAD_DRV = 1 << 0`, `DOS_CAP_MOUNT = 1 << 1`, `DOS_CAP_SPAWN = 1 << 2`, `DOS_CAP_HW_ACCESS = 1 << 3`, `DOS_CAP_ALL = 0x0F`. Effective child mask = `parent.cap_mask & cap_mask`.
* **Bind mode flags:** `DOS_BIND_REPLACE = 0`, `DOS_BIND_BEFORE = 1`, `DOS_BIND_AFTER = 2`, OR-able with `DOS_BIND_CREATE = 0x10` (`MCREATE`).
* **Pipe flags:** `DOS_PIPE_STREAM = 0`, `DOS_PIPE_MSG = 1`.
* **Futex flags (18A):** `DOS_WAIT_PRIVATE = 0`, `DOS_WAIT_SHARED = 1` (reserved).
* **Small ABI rules:** `DosQueryTime` accepts `NULL` for either out-pointer. `DosCreateSection(0, prot, backing_fid, out)` derives size from `Tstat` when `backing_fid != DOS_INVALID_FID`; anonymous `size == 0` returns `DOS_ERR_INVALID_ARG`. `DosCreateProcess` borrows `exe_fid` and requires it to be opened read-only. `DosMount` duplicates the channel endpoint internally and leaves `server_fid` open for the caller to clunk.

### 5.3 Canonical `dos.h` Header (Identical to `mtdos-design.md`)

```c
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define DOS_API_VERSION   1u
#define DOS_INVALID_FID   0xFFFFFFFFu
#define DOS_NO_TAG        0xFFFFu

#define DOS_CAP_LOAD_DRV  (1u << 0)
#define DOS_CAP_MOUNT     (1u << 1)
#define DOS_CAP_SPAWN     (1u << 2)
#define DOS_CAP_HW_ACCESS (1u << 3)
#define DOS_CAP_ALL       0x0000000Fu

#define DOS_BIND_CREATE   0x10u
#define DOS_WAIT_PRIVATE  0u
#define DOS_WAIT_SHARED   1u /* Reserved for cross-process section futexes */

typedef uint32_t DosStatus;   /* 0 = DOS_OK */
typedef uint32_t DosFid;
typedef uint64_t DosHandle;
typedef uint16_t DosTag;

typedef struct DosStr    { const char* ptr; size_t len; } DosStr;
typedef struct DosBuf    { const uint8_t* ptr; size_t len; } DosBuf;
typedef struct DosMutBuf { uint8_t* ptr; size_t len; } DosMutBuf;

/* 16 bytes aligned in memory; packed 13 bytes on base-proto wire. */
typedef struct DosQid {
    uint8_t  kind;
    uint8_t  _pad[3];
    uint32_t version;
    uint64_t path;
} DosQid;

typedef enum DosBindMode {
    DOS_BIND_REPLACE = 0,
    DOS_BIND_BEFORE  = 1,
    DOS_BIND_AFTER   = 2,
} DosBindMode;

typedef enum DosShutdownMode {
    DOS_SHUT_READ  = 1,
    DOS_SHUT_WRITE = 2,
    DOS_SHUT_BOTH  = 3,
} DosShutdownMode;

#define DOS_PROT_READ  1u
#define DOS_PROT_WRITE 2u
#define DOS_PROT_EXEC  4u /* never together with DOS_PROT_WRITE */

#define DOS_OP_READ  1u /* DosCompletion.op */
#define DOS_OP_WRITE 2u

/* Fixed 32-byte async completion entry returned by DosWaitMany (6A / 17A). */
typedef struct DosCompletion {
    DosTag    tag;
    uint8_t   op;
    uint8_t   flags;
    DosStatus status;
    uint64_t  user_data;
    uint64_t  bytes;
    uint64_t  reserved;
} DosCompletion;

typedef struct DosStartupInfo {
    uint32_t      abi_version;
    uint32_t      flags;
    DosFid        stdin_fid;
    DosFid        stdout_fid;
    DosFid        stderr_fid;
    uint32_t      argc;
    const DosStr* argv;
    DosStr        cwd;
    uint32_t      cap_mask;
    uint32_t      reserved0;
} DosStartupInfo;

typedef int32_t (*DosEntryFn)(const DosStartupInfo* info);

/* Namespace, CWD & I/O */
DosStatus DosBind(DosStr src, DosStr dst, uint32_t mode);
DosStatus DosMount(DosFid server_fid, DosStr dst, uint32_t mode, DosBuf attach_args);
DosStatus DosPostSrv(DosStr name, DosFid server_end);
DosStatus DosWalk(DosStr path, uint32_t flags, DosFid* out_fid, DosQid* out_qid);
DosStatus DosOpen(DosFid fid, uint8_t mode, uint32_t* out_iounit);
DosStatus DosCreate(DosFid dir_fid, DosStr name, uint8_t mode, uint8_t kind,
                    DosFid* out_fid, DosQid* out_qid, uint32_t* out_iounit);
DosStatus DosRead(DosFid fid, uint64_t offset, DosMutBuf out, size_t* out_read);
DosStatus DosWrite(DosFid fid, uint64_t offset, DosBuf in, size_t* out_written);
DosStatus DosStat(DosFid fid, DosMutBuf out_stat, size_t* out_len);
DosStatus DosWstat(DosFid fid, DosBuf in_stat);
DosStatus DosRemove(DosFid fid);
DosStatus DosClunk(DosFid fid);
DosStatus DosPipe(DosFid* out_a, DosFid* out_b, uint32_t flags);
DosStatus DosShutdown(DosFid fid, uint32_t how);
DosStatus DosSetCwd(DosStr path);
DosStatus DosGetCwd(DosMutBuf out, size_t* out_len);

/* Async submission, cancellation & per-thread completion ring (6A / 17A) */
DosStatus DosReadAsync(DosFid fid, uint64_t offset, DosMutBuf out,
                       uint64_t user_data, DosTag* out_tag);
DosStatus DosWriteAsync(DosFid fid, uint64_t offset, DosBuf in,
                        uint64_t user_data, DosTag* out_tag);
DosStatus DosFlush(DosTag old_tag);
DosStatus DosWaitMany(DosCompletion* out_events, uint32_t cap,
                      uint64_t timeout_ns, uint32_t* out_count);

/* Processes, Threads, Handles & Futex Sync (14A / 16A / 18A) */
DosStatus DosCreateProcess(DosFid exe_fid, const DosStartupInfo* startup,
                           uint32_t ns_flags, uint32_t cap_mask,
                           DosHandle* out_proc);
DosStatus DosWaitProcess(DosHandle proc, uint64_t timeout_ns, int32_t* out_exit_code);
_Noreturn void DosExitProcess(int32_t exit_code);
DosStatus DosCreateThread(void (*entry)(void*), void* arg, size_t stack_size,
                          DosHandle* out_thread);
DosStatus DosWaitThread(DosHandle thread, uint64_t timeout_ns, int32_t* out_exit_code);
_Noreturn void DosExitThread(int32_t exit_code);
DosStatus DosCloseHandle(DosHandle handle);
DosStatus DosSetThreadPointer(uintptr_t tp);
DosStatus DosWaitAddress(const volatile uint32_t* addr, uint32_t expected,
                         uint32_t flags, uint64_t timeout_ns);
DosStatus DosWakeAddress(const volatile uint32_t* addr, uint32_t flags,
                         uint32_t max_wake);

/* Memory, Sections & Shared Rings (13A / 14A) */
DosStatus DosReserveRange(size_t len, size_t align, void** out_base);
DosStatus DosCreateSection(uint64_t size, uint32_t prot, DosFid backing_fid,
                           DosHandle* out_section);
DosStatus DosMapView(DosHandle section, uint64_t offset, size_t len,
                     uint32_t prot, void* desired_addr, void** out_addr);
DosStatus DosUnmapView(void* addr, size_t len);
DosStatus DosProtectView(void* addr, size_t len, uint32_t prot);
DosStatus DosMapRing(uint64_t section_id, uint32_t flags,
                     void** out_addr, size_t* out_len);

/* Time, Entropy & Dynamic Kernel Drivers (9C) */
DosStatus DosQueryTime(uint64_t* out_mono_ns, uint64_t* out_unix_ns);
DosStatus DosGetRandom(DosMutBuf out);
DosStatus DosLoadDriver(DosFid sys_fid, DosBuf cfg, DosBuf ports, uint32_t* out_driver_id);
DosStatus DosUnloadDriver(uint32_t driver_id, uint32_t flags);

/* User-Mode Loader (Ldr*) & Minimal CRT Runtime (26B / 27A / 28A / 29A) */
void      LdrInitializeThunk(const DosStartupInfo* info);
DosStatus LdrLoad(DosStr name, DosHandle* out_module);
DosStatus LdrUnload(DosHandle module);
DosStatus LdrGetSymbol(DosHandle module, DosStr symbol, void** out_addr);

void*     DosHeapAlloc(size_t size, size_t align);
void*     DosHeapRealloc(void* ptr, size_t old_size, size_t new_size, size_t align);
void      DosHeapFree(void* ptr, size_t size, size_t align);
const DosStartupInfo* DosGetStartupInfo(void);
_Noreturn void DosAbort(DosStatus code, DosStr reason);

#ifdef __cplusplus
}
#endif
```

### 5.4 Export Implementation Routing

| API Group | Exported Functions | Implemented By | Kernel Syscall Trap? |
| :--- | :--- | :--- | :--- |
| **Namespace, CWD & I/O** | `DosBind`, `DosMount`, `DosPostSrv`, `DosWalk`, `DosOpen`, `DosCreate`, `DosRead`, `DosWrite`, `DosStat`, `DosWstat`, `DosRemove`, `DosClunk`, `DosPipe`, `DosShutdown`, `DosSetCwd`, `DosGetCwd` | `dosdll-dll` -> `dosdll-sys` | Yes |
| **Async & Completion (6A / 17A)** | `DosReadAsync`, `DosWriteAsync`, `DosFlush`, `DosWaitMany` | `dosdll-dll` -> `dosdll-sys` | Yes |
| **Processes, Threads & Futex** | `DosCreateProcess`, `DosWaitProcess`, `DosCreateThread`, `DosWaitThread`, `DosExitThread`, `DosCloseHandle`, `DosSetThreadPointer`, `DosWaitAddress`, `DosWakeAddress` | `dosdll-dll` -> `dosdll-sys` *(+ TLS setup in `dosdll-rt` for `DosCreateThread`)* | Yes |
| **Exit Wrapper (28A)** | `DosExitProcess` | `dosdll-dll` -> `dosdll-rt` -> `raw_exit_process` | Runs `DT_FINI_ARRAY`, then raw trap |
| **Memory, Sections & Rings** | `DosReserveRange`, `DosCreateSection`, `DosMapView`, `DosUnmapView`, `DosProtectView`, `DosMapRing` | `dosdll-dll` -> `dosdll-sys` | Yes |
| **Time, Entropy & Drivers** | `DosQueryTime`, `DosGetRandom`, `DosLoadDriver`, `DosUnloadDriver` | `dosdll-dll` -> `dosdll-sys` | Yes |
| **Dynamic Loader (`Ldr*`)** | `LdrInitializeThunk`, `LdrLoad`, `LdrUnload`, `LdrGetSymbol` | `dosdll-dll` -> `dosdll-ldr` | User mode (calls `DosWalk`/`Open`/`ReserveRange`/`CreateSection`/`MapView`/`ProtectView`) |
| **Minimal CRT & Heap (29A)** | `DosHeapAlloc`, `DosHeapRealloc`, `DosHeapFree`, `DosGetStartupInfo`, `DosAbort` | `dosdll-dll` -> `dosdll-rt` | User mode (slab arenas via `DosCreateSection`/`MapView`; `DosAbort` calls `DosWrite` + `raw_exit_process`) |

---

## 6. Ecosystem Boundaries (Callers of `dos.dll`)

* **`sdk/std` (`sdk-std`, M1):** Safe `#![no_std]` Rust wrapper over `dos.dll` (RAII `DosFid`/`DosHandle`, typed I/O, pipelines, `GlobalAlloc` over `(ptr, size, align)`). Depends internally on `base-abi` and links `dos.dll` dynamically.
* **`sdk/udrv` (`sdk-udrv`, M2):** Ring 3 driver server loop (publishing via `DosPipe` + `DosPostSrv`, **15A**) & BAR/IRQ/DMA helpers layered on `sdk-std` + `base-proto` + `base-ring`, running inside `DOS_NS_CLEAN` sandboxes with explicit `cap_mask` (**16A**, **32A**).
* **`sdk/crt` (`sdk-crt`, M3):** Optional C runtime shim targeting `dos.dll` directly (adds malloc size headers for standard `free(ptr)` per **29A**).
* **Rust `library/std` PAL (`pal::mtdos`, M3 — Decision 8A Phase 2):** Upstream Rust standard library platform abstraction targeting `dos.dll` exclusively.

---

## 7. Error Handling & Edge-Case Requirements

* **Bootstrap Failures:** Malformed `DosStartupInfo` (wrong `abi_version`), corrupt `*.exe`/`*.dll` headers, circular `DT_NEEDED`, or missing `\lib\` dependencies during `LdrInitializeThunk` invoke `DosAbort` with `DOS_ERR_ABI_MISMATCH`, `DOS_ERR_BAD_FORMAT`, or `DOS_ERR_NOT_FOUND`.
* **Runtime `Ldr*` Failures:** Errors during `LdrLoad`, `LdrUnload`, or `LdrGetSymbol` return `DosStatus` cleanly with full rollback (`DosUnmapView`, `DosCloseHandle`, `DosClunk`).
* **Partial Read/Write & Cancellation:** `DosRead`/`DosWrite` return `DOS_OK` with `0` bytes read for EOF; async requests cancelled via `DosFlush` settle cleanly in `DosWaitMany` before `Rflush` completes (**20A**).
* **No Path Parsing in `dos.dll`:** `dos.dll` never interprets `\` or drive letters (`A:`–`Z:`); it validates non-null bounds and rejects interior NUL bytes before handing `DosStr` to `doskrnl-ns` (**2A**).

---

## 8. Verification Gates & Milestone Alignment

Matches `mt_dos_roadmap.md`:
* `cargo xtask check-deps`: Verifies `dosdll-sys` -> `dosdll-rt` -> `dosdll-ldr` -> `dosdll-dll` edges, zero `base/bootabi` import, and zero third-party deps.
* `cargo xtask check-safety`: Verifies `SAFETY.md` and required `unsafe` deny lints across all four `dosdll/*` crates.
* `cargo xtask check-elf`: Asserts `dos.dll` passes `base_rtl::elf64`, `-z separate-code`, strict $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, `PT_GNU_RELRO`, `PT_NOTE` (`namesz = 7`, `MT_KIND_DLL`), `DT_SONAME = dos.dll`, zero `DT_NEEDED`, zero `PT_TLS`, and that `sm.exe`/`cmd.exe` link **only `dos.dll`**.
* `cargo xtask check-aarch64`: Compile-checks `dos.dll` (`aarch64-unknown-mtdos`) on every change (**11A**).
* `cargo xtask test-qemu`: Exercises `LdrInitializeThunk`, slab heap, `DosReserveRange`/`DosMapView`, `DosPipe`, `DosCreateProcess`, `DosWaitProcess`, `DosSetCwd`/`DosGetCwd`, and `cmd.exe` end-to-end under QEMU/OVMF.
