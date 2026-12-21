# MtOS General Design, Architecture & Philosophy

| Field | Value |
| :--- | :--- |
| **System Name** | MtOS (*Modern Technology Operating System*) |
| **Kernel Binary** | `mtoskrnl.exe` (built from `mtoskrnl/ex`, crate `mtoskrnl-ex`) |
| **Runtime Binary** | `mtos.dll` (built from `mtdll/dll`, crate `mtdll-dll`) |
| **Document Version** | 2.1 (Reconciled with Decisions `1A`–`12A` and `13A`–`33A` / `22B`) |
| **Primary Audience** | Human maintainers and AI coding agents implementing MtOS |
| **Target Architectures** | Architecture-independent 64-bit little-endian (`amd64` primary bring-up; `aarch64` CI compile-checked) |
| **Language & Safety** | Rust `#![no_std]` core, safe-first (`#![forbid(unsafe_code)]` default), strict acyclic Cargo DAG |
| **Binary Format** | ELF64 (`ELFCLASS64`, `ELFDATA2LSB`, `ET_DYN`) with `.exe`, `.dll`, and `.sys` extensions |
| **Naming Prefix** | Workspace crates: path-derived (`mtoskrnl/ke/vm` -> `mtoskrnl-ke-vm`) · Ring 0 drv: `sys-*` · Ring 3 drv: `udrv-*` · Utils: `util-*` · Syscalls: `Mt<Action>` · Error: `MtStatus` |

**Companion Documents:**
* **Runtime library (`mtos.dll`), loader & C ABI:** `mtdll-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `mtoskrnl-design.md`
* **Ordered slices, verification gates, M1 DoD & post-M1 phases:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Design Philosophy & Core Principles

MtOS (*Modern Technology Operating System*) blends three distinct ideas into a minimal, single-user, safe-Rust-first 64-bit operating system:

1. **Plan 9-Style Uniform Namespace with Classic Windows Ergonomics:**
   Every OS resource—processes, environment variables, pipes, devices, networking, and published IPC services—lives as files under the virtual system root `\`. Classic disk volumes remain clean drive-letter roots (`A:`–`Z:`) stored as sibling namespace keys rather than nested symlinks or Unix-style root mounts. Backslash (`\`) is the sole canonical separator.
2. **Safe-Rust-First & Minimal Trusted Computing Base:**
   All core logic defaults to `#![no_std]` and `#![forbid(unsafe_code)]`. Where hardware interaction, atomic rings, loaders, or C ABIs demand `unsafe`, it is isolated behind typed contracts, minimal audited modules, and three-tier safety documentation. Core crates maintain zero external `crates.io` dependencies (with one strictly isolated, audited exception for Milestone 1–4 networking: `smoltcp`, Option Y).
3. **Strict Acyclic Layering & Clean Contracts:**
   Every subsystem connects through a strict directed acyclic graph (DAG) with cycle-breaking trait hooks wired exclusively at the composition root (`mtoskrnl/ex`). Out-of-tree drivers (Ring 0 `*.sys` and Ring 3 `udrv-*.exe`) compile independently against stable ABI/protocol contracts (`base-kabi`, `base-proto`) and never reach into kernel internals.
4. **Unified Binary & Runtime Model:**
   All executables, shared libraries, kernel images, and kernel drivers share one strict, stripped-safe little-endian ELF64 `ET_DYN` container validated solely through program headers (`phdr`) and distinct `PT_NOTE` kind tags (`MT_KIND_KRNL`, `MT_KIND_EXE`, `MT_KIND_DLL`, `MT_KIND_SYS`) with mandatory $\text{W} \oplus \text{X}$ enforcement. In user space, `mtos.dll` is the single runtime library required by native programs—eliminating the multi-DLL web of legacy platforms.
5. **Single Protocol for Everything:**
   A lightweight 7-byte little-endian 9P2000-inspired wire codec (`base-proto`) unifies Ring 0 built-in servers, loadable `*.sys` drivers, and Ring 3 `udrv-*.exe` driver servers behind a single `Server` trait with explicit caller context (`ReqCtx`). High-throughput bulk data bypasses message framing via lock-free shared-memory `base-ring` sections.
6. **Clean Ring 0 / Ring 3 Separation:**
   The kernel never parses configuration files (TOML belongs exclusively in Ring 3 `sm.exe`), never performs path lookups during binary or driver loading (callers pass open `MtFid` handles), never exposes BSD sockets (networking is entirely file-based under `\net\`), and enforces a minimal drop-only capability bitmask (`cap_mask`) on spawned processes to prevent `MTOS_NS_CLEAN` sandboxes from escalating into Ring 0.

---

## 2. Agent Operating Rules & Hard Constraints

Before creating files, adding dependencies, or editing code anywhere in MtOS, follow these mandatory rules verbatim:

### 2.1 Mandatory Rules (MUST / MUST NOT)

1. **MUST** keep every workspace crate dependency edge strictly matching Section 5.2 (DAG). **MUST NOT** introduce cyclic imports or upward imports.
2. **MUST** use `#![no_std]` in `base/*`, `mtoskrnl/*`, `boot/*`, `mtdll/*`, `drv/sys/*`, and Milestone 1 user binaries (`sm.exe`, `cmd.exe`). Heap allocation uses `extern crate alloc` only after the crate's allocator is initialized.
3. **MUST** place `#![forbid(unsafe_code)]` at the crate root of every crate not explicitly authorized to use `unsafe` in Section 6.3.
4. **MUST** isolate any required `unsafe` block to the smallest possible module, enable `#![deny(unsafe_op_in_unsafe_fn)]`, `#![deny(clippy::undocumented_unsafe_blocks)]`, and `#![deny(clippy::missing_safety_doc)]`, add a `// SAFETY:` comment above every `unsafe` block/impl, add `# Safety` docs to every `unsafe fn`, and maintain a crate-level `SAFETY.md`.
5. **MUST NOT** add any third-party crate to `base/` or `mtoskrnl/`, with **one sole audited exception (Option Y)**: `smoltcp` (with `default-features = false`, `#![no_std]`) strictly inside `mtoskrnl/sv/net` (`mtoskrnl-sv-net`). Because `#![forbid(unsafe_code)]` does not constrain dependencies, `xtask check-safety` MUST explicitly audit the `unsafe` footprint of `smoltcp` and its allowlisted transitive crates.
6. **MUST NOT** place architecture-specific registers, instructions, port I/O, page-table constants, interrupt-controller logic, ACPI/DT parsing, or hardcoded physical addresses outside `mtoskrnl/hal/*` (and syscall trap stubs in `mtdll/sys`, or minimal boot transition code in `boot/efi/src/arch/*`).
7. **MUST** use **backslash (`\`)** as the canonical path separator in `mtoskrnl-ns` (`SEP = '\\'`). **MUST** reject any path containing `/` with `MTOS_ERR_INVALID_ARG`. **MUST NOT** implement POSIX `/` root paths or NT UNC `\\server\share` syntax.
8. **MUST** keep filesystem and device servers completely unaware of drive letters (`A:`–`Z:`) and path separators. `mtoskrnl-ns` parses paths and transmits pre-split segment slices in `Twalk`.
9. **MUST** pass open `MtFid` handles (never path strings) into kernel calls that load binaries (`MtCreateProcess`, `MtLoadDriver`) to prevent Ring 0 path lookups and TOCTOU races. `exe_fid` MUST be opened read-only and is borrowed (caller clunks it).
10. **MUST** keep `mtos.dll` as the **only** runtime `.dll` required for regular `main()` programs and standard libraries (`sdk-std`, C runtimes, future Rust `std` PAL).
11. **MUST** enforce strict $\text{W} \oplus \text{X}$ (`RX` / `R` / `RW`, never `RWX`) on every loaded ELF64 binary (`mtoskrnl.exe`, `*.exe`, `*.dll`, `*.sys`).
12. **MUST** use checked arithmetic (`checked_add`, `checked_mul`, `checked_sub`) when parsing ELF64 headers, FDT blobs, `base-proto` frames, partition tables, filesystem structures, or user-supplied buffer sizes.
13. **MUST** name every workspace crate after its path, with `/` replaced by `-` (`base/abi` -> `base-abi`, `mtoskrnl/ke/vm` -> `mtoskrnl-ke-vm`); out-of-tree driver crates keep their artifact names. **MUST** prefix Ring 0 drivers with `sys-` (`sys-*.sys`), Ring 3 drivers with `udrv-` (`udrv-*.exe`), syscalls with `Mt<Action>`, and errors with `MtStatus`. **MUST NOT** use `nt-` prefixes, `Nt*` syscall names, or `ntdll.dll`.
14. **MUST** keep `drv/` excluded from the kernel Cargo workspace so `sys-*.sys` and `udrv-*.exe` drivers compile independently against stable `base-kabi` / `base-proto` contracts.
15. **MUST** run `xtask` verification gates (see `mtos_roadmap.md`) before claiming a milestone or subsystem complete.
16. **MUST** start every source file (`*.rs`, `*.ld`, and any future C/asm sources) with the MPL 2.0 notice: `This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.` (as a `//` or `/* */` comment).

### 2.2 Explicitly Out-of-Scope Concepts for Milestone 1

Do **not** introduce the following during Milestone 1 unless explicitly instructed (see `mtos_roadmap.md` for deferred scheduling):

* Multi-user accounts, passwords, SIDs, ACLs, tokens, `winlogon`, `lsass`.
* Windows Registry, hives, `.LOG` files, COM/RPC, Win32/POSIX/OS/2 subsystems.
* SHA-256 manifest pinning or Ed25519 signature verification for `.sys` drivers (**9C**).
* Unified kernel/FS page cache implementation (only define the `BackingPager` trait hook per **4A**; M1 uses eager `Tread` COW sections per **13A**).
* SMP Application Processor (AP) bring-up or IPI shootdowns (only keep per-CPU struct layout, `Irql` tokens, and global lock-rank assertions SMP-ready per **5A**).
* Upstream Rust `library/std` PAL (`pal::mtos`) (use `#![no_std]` + `sdk-std` for M1 per **8A**).
* Graphics/GUI stack (`\dev\draw`, `\dev\mouse`, `wm.exe`, `sdk-draw`).
* USB HID / mouse drivers (only COM1 serial RX + `amd64` `sys-ps2kbd.sys` are in M1 per **22B**).
* Live NIC drivers, live IPv4 TCP/UDP traffic, IPv6, DHCP, or DNS inside `mtoskrnl-sv-net` (M1 keeps `\net\` loopback/stub only per **24A**).
* Dynamic TLS (`DTV`, `__tls_get_addr`, `R_AARCH64_TLSDESC`) for runtime-loaded `*.dll`s (**27A**).
* Cross-process shared-section futex keying (`MTOS_WAIT_SHARED`, **18A**).
* Real Raspberry Pi hardware drivers (keep `mtoskrnl-hal-fw-dt` / `mtoskrnl-hal-plat-rpi` traits clean and `aarch64` QEMU `virt` compile-checked only per **11A**).

---

## 3. Locked Architecture Decisions (`1A`–`33A`)

All choices below are final. Do not re-open or introduce conflicting designs.

### 3.1 Foundation Decisions (`1A`–`12A`)

| ID | Topic | Locked Choice | Implementation Consequence |
| :--- | :--- | :--- | :--- |
| **1A** | `base-proto` wire format | Custom 9P2000-style LE binary codec | 7-byte header: `size[4] msg_type[1] tag[2] payload[...]`. Zero third-party serde crates. |
| **2A** | Path case sensitivity | Hybrid prefix/server rule | ASCII case-insensitive for `\` mount prefixes and `A:`–`Z:` roots; target server controls case below mount point. |
| **3A** | Config file format | TOML in Ring 3 only | `\cfg\*.toml` and `\cfg\mounts` parsed strictly by `sm.exe`. Kernel and bootloader **never** parse TOML. |
| **4A** | Page-cache coherency | Two-phase | Phase 1 (M1): FS servers own cache; sections use eager `Tread` COW (**13A**). Reserve `BackingPager` hook for Phase 2. |
| **5A** | Concurrency model | Single-core bring-up, SMP-ready | One CPU executes in M1; use `PerCpu` structs, `Irql` tokens, and global lock-rank table from Day 1. |
| **6A** | Async multiplexing | Tagged `mtoskrnl-msg` + completion ring | Concurrent requests with `tag: u16`, `MtFlush(old_tag)` cancellation, and `MtWaitMany` returning 32-byte `MtCompletion`s. |
| **7A / Opt Y** | `mtoskrnl-sv-net` stack | `smoltcp` behind `NetEngine` trait | Sole audited third-party crate in `mtoskrnl/sv/net` (`default-features = false`, `#![no_std]`). |
| **8A** | `mtos.dll` & Rust `std` | `sdk-std` first, `std` PAL later | M1 programs use `#![no_std]` + `sdk-std` linking `mtos.dll` only. Defer `pal::mtos` until ABI stabilizes. |
| **9C** | `.sys` verification | Minimal MVP check | Validate ELF64 header, `e_machine`, `PT_NOTE` (`MT_KIND_SYS`), and `KDRV_ABI_VERSION`. No crypto checks in M1. |
| **10B** | Third-party deps | Zero external crates in core | Zero `crates.io` deps in `base/` and `mtoskrnl/` except Option Y (`smoltcp` + allowlist in `xtask/`). |
| **11A** | Bring-up targets | `amd64` QEMU/OVMF + `sys-fat` | Primary test loop on `amd64` QEMU/OVMF; `aarch64` QEMU `virt` MUST compile-check in CI on every change. |
| **12A** | Milestone 1 DoD | Boot to `cmd.exe` + pipe | `bootx64.efi` -> `mtoskrnl.exe` -> core `\*\` + `C:\` (`sys-fat.sys`) -> `sm.exe` -> `cmd.exe` (`dir`, `type`, `cd`, `a.exe \| b.exe`). |

### 3.2 Reconciled Design & Implementation Decisions (`13A`–`33A` / `22B`)

| ID | Topic | Locked Choice | Implementation Consequence |
| :--- | :--- | :--- | :--- |
| **13A** | Multi-segment mapping & M1 sections | `MtReserveRange` + `desired_addr` + `len` on `MtUnmapView`; eager `Tread` COW in M1 | Keeps ELF policy in `mtdll-ldr`; unblocks M1 file-backed sections before Phase 2 `BackingPager`. |
| **14A** | Missing v1 `mtos.h` syscalls | Full set in `MTOS_API_VERSION = 1` | Adds `MtWaitProcess`, `MtWaitThread`, `MtCloseHandle`, `MtSetCwd`/`MtGetCwd`, `MtWstat`, `MtMapRing`, `MtSetThreadPointer`, `MtPostSrv`. |
| **15A** | Ring 3 server publishing | Plan 9 pipe-post into `\srv\<name>` | Server allocates `MtPipe`, posts server end via `MtPostSrv`, and speaks `base-proto` over the local end. |
| **16A** | `MTOS_NS_CLEAN` sandbox boundary | Drop-only `cap_mask: u32` on `MtCreateProcess` | `MTOS_CAP_LOAD_DRV`, `MTOS_CAP_MOUNT`, `MTOS_CAP_SPAWN`, `MTOS_CAP_HW_ACCESS`; child gets `parent & cap_mask`. |
| **17A** | Completion ring & async buffers | Per-thread ring; slot reserved on submit; M1 bounce buffers | Returns `MTOS_ERR_WOULD_BLOCK` when ring full; prevents use-after-unmap in Ring 0. |
| **18A** | Futex keying | 4-byte aligned `(AddressSpaceId, va)` in M1 | Spurious wakeups permitted; reserves `MTOS_WAIT_SHARED` for `(section_id, offset)` later. |
| **19A** | `Namespace` split & `cwd` case | Split `MountTable` from `ProcessIoState` | Clones `root_fid`s on `MTOS_NS_COPY`; preserves `cwd` case; rejects `/`; clones `dir_fid` before `Tcreate`. |
| **20A** | `Server` routing, `Tflush` & `Stat` | `ReqCtx { client, tag }`, `fid`/`tag` remapping, length-prefixed `Stat` | Fixes `\env\`/`\vol\` identity & concurrent `fid`s; `old_tag` settles before `Rflush`; leading `len: u16` on `Stat`. |
| **21A** | `HostApi` / `DriverVtable` v1 | Expanded stable v1 driver ABI | Adds client-channel IPC, PCI config R/W, `unmap_mmio`/`dealloc_dma`/DMA sync, time, sleep/yield, arch-gated port I/O, `on_flush`, IRQL rules. |
| **22B** | M1 interactive console input | **COM1 serial RX + Ring 0 `sys-ps2kbd.sys` in M1** | Typing works in both QEMU GUI display and headless `-nographic` serial; `sys-ps2kbd.sys` is `amd64`-only (`boot = false`). |
| **23B** | Boot disk & partition layout | Single GPT FAT32 partition (ESP + `C:\`) | Minimal MBR/GPT parser inside `sys-fat.sys` for M1/M2; unified disk image across QEMU and Pi 4. |
| **24A** | `mtoskrnl-sv-net` (`smoltcp`, Option Y) | Audit `smoltcp` `unsafe`; add `mtoskrnl-ke-vm` + `NetDeviceHook`; loopback/stub in M1 | IPv4 TCP/UDP in M2+; IPv6/DHCP/DNS deferred. |
| **25A** | Kernel `PT_NOTE` kind tag | Dedicated `MT_KIND_KRNL = 0x4D54_0004` | Hard boundary: `boot/` accepts `MT_KIND_KRNL` only; `MtCreateProcess` accepts `MT_KIND_EXE` only. |
| **26B** | `LdrUnload(mtos.dll)` & cycles | `MTOS_ERR_BUSY` on `mtos.dll`; reject circular `DT_NEEDED` | Circular dependency graph returns `MTOS_ERR_BAD_FORMAT`. |
| **27A** | DLL search path & dynamic TLS | `\lib\` only; forbid `PT_TLS` in `LdrLoad` DLLs (M1) | Avoids exe-dir DLL hijacking; defers `DTV` / `__tls_get_addr` / `R_AARCH64_TLSDESC`. |
| **28A** | `MtExitProcess` & destructors | `mtdll-rt` wrapper runs `DT_FINI_ARRAY` before raw exit trap | `MtAbort` invokes raw exit trap directly, bypassing destructors. |
| **29A** | `mtdll-rt` heap | Segregated-freelist/slab arena over 64 KiB–1 MiB sections | Keeps `(ptr, size, align)` ABI for `sdk-std`; `sdk/crt` adds size headers for `free`. |
| **30B** | `BootInfo` / `MTDB` crate | New `base/bootabi` (`base-bootabi`) crate | Shared solely by `boot/` and `mtoskrnl/hal/*`; keeps UEFI structs out of `base-abi`. |
| **31A** | `aarch64` UART & VirtIO transport | `#![forbid(unsafe_code)]` `base-rtl::fdt`; PCI + MMIO VirtIO | Reused by `bootaa64.efi` and `mtoskrnl-hal-fw-dt`; no hardcoded board addresses. |
| **32A** | Ring 3 DMA without IOMMU | `MTOS_CAP_HW_ACCESS` direct-DMA mode (M2) | Explicitly non-DMA-isolated without IOMMU; upgrades to IOMMU domains in M3. |
| **33A** | Naming, layout & doc alignment | `sys-*.sys` / `udrv-*.exe`, `C:\MTOS\Programs\` for OS executables (`fsdir-design.md`), drop `base-ring -> base-abi` | `sm.exe` skips `boot = true` in `drivers.toml`; standardizes all 5 companion specs. |

---

## 4. Terminology & Disambiguation

Do **not** confuse MtOS concepts with classic Windows NT 5.0 (2000), Unix/POSIX, or unmodified Plan 9:

| Term | Exact Meaning in MtOS | What It Is NOT |
| :--- | :--- | :--- |
| **`mtoskrnl.exe`** | The ELF64 kernel binary built from `mtoskrnl/ex` (`MT_KIND_KRNL`). | Not a PE32+ file, not `ntoskrnl.exe`, not launchable via `MtCreateProcess`. |
| **`mtos.dll`** | Sole Ring 3 runtime ELF64 shared library (`mtos.h` + `Ldr*` + heap/CRT). | Not `ntdll.dll`, not paired with `kernel32.dll`/`msvcrt.dll`. |
| **`sm.exe`** | Session Manager & supervisor in `C:\MTOS\Programs\sm.exe` (first Ring 3 process; parses `\cfg\*`, spawns non-boot drivers, mounts secondary volumes, launches `cmd.exe`). | Not `smss.exe` + `services.exe` + `winlogon.exe` split across 3 daemons. |
| **`cmd.exe`** | Native MtOS CLI shell in `C:\MTOS\Programs\cmd.exe` (uses `MtPipe` + `MtWaitProcess`). | Not a Win32 console app hosted by `csrss.exe`. |
| **`MtFid` (`fid`)** | Per-process `u32` handle referencing `(ChannelId, server_fid, Qid, offset, mode)` in `ProcessIoState`. | Not a typed NT kernel object pointer (`FILE_OBJECT`, `KEY_BODY`, `EVENT`). |
| **`base-proto` Server** | Any Ring 0 crate, `sys-*.sys`, or Ring 3 `udrv-*.exe` implementing `Server` (or speaking `base-proto` over a posted pipe). | Not an NT WDM driver using IRPs and `IO_STACK_LOCATION`. |
| **`sys-*.sys`** | Dynamically loadable **Ring 0** ELF64 driver (`ET_DYN`, `MT_KIND_SYS`, `HostApi`/`DriverVtable`). | Not a PE32+ file importing `ntoskrnl.exe` symbols. |
| **`udrv-*.exe`** | Dynamically loadable **Ring 3** ELF64 driver server (e.g., `udrv-kbd.exe`). No `.udrv` extension is used. | Not a privileged kernel module. |
| **`\`** (System root) | Root of OS virtual namespaces (`\proc\`, `\env\`, `\srv\`, `\vol\`, `\pipe\`, `\net\`, `\dev\`, `\lib\`). | Not a POSIX root containing user files (`C:\` holds disk files). |
| **`A:`–`Z:`** | Drive-letter roots stored as sibling `RootPrefix::Drive(u8)` keys in `MountTable`. | Not symlinks under `\??\`. |
| **`base-ring`** | Shared-memory lock-free SPSC/MPSC ring buffer for zero-copy bulk I/O data planes. | Not an IRP or MDL chain. |

---

## 5. Repository Layout & Strict Acyclic Crate DAG

### 5.1 Canonical Directory Layout

```text
mtoskrnl/                        # Kernel workspace -> outputs mtoskrnl.exe
  ex/         (mtoskrnl-ex)        # Layer 4: composition root, Phase 0/1 boot
  drv/        (mtoskrnl-drv) # Layer 3: .sys ELF64 loader & 5-step quiesce
  sv/
    srv/      (mtoskrnl-sv-srv)     # Layer 3: \srv\ service channel directory
    proc/     (mtoskrnl-sv-proc)    # Layer 3: \proc\ process/thread inspection
    env/      (mtoskrnl-sv-env)     # Layer 3: \env\ environment variables
    vol/      (mtoskrnl-sv-vol)     # Layer 3: \vol\ mounted drive letter list
    dev/      (mtoskrnl-sv-dev)     # Layer 3: \dev\ base (null, zero, cons, kdrv/ctl)
    dt/       (mtoskrnl-sv-dt)      # Layer 3: \dev\dt\ device-tree devices (read-only)
    pipe/     (mtoskrnl-sv-pipe)    # Layer 3: \pipe\ full-duplex pipes
    net/      (mtoskrnl-sv-net)     # Layer 3: \net\ TCP/IP stack (Option Y: smoltcp)
  ps/         (mtoskrnl-ps)          # Layer 2: processes, threads, caps, ns inheritance
  ns/         (mtoskrnl-ns)          # Layer 2: MountTable, ProcessIoState, union dirs
  msg/        (mtoskrnl-msg)         # Layer 2: tagged T/R routing, fid/tag remap, Flush
  mm/         (mtoskrnl-mm)  # Layer 2: VADs, reserve/map, COW, BackingPager hook
  ke/
    vm/       (mtoskrnl-ke-vm)   # Layer 1a: PFN DB, page tables, kernel heap, DMA/MMIO
    ts/       (mtoskrnl-ke-ts)   # Layer 1b: scheduler, DPCs, futex wait queues
  hal/      (mtoskrnl-hal)      # Layer 0: CPU, Platform & Firmware abstraction; the crate here
                                # picks the target's cpu/fw/plat behind one set of names
    core/     (mtoskrnl-hal-core)         # Traits & arch-neutral types only
    cpu/
      amd64/  (mtoskrnl-hal-cpu-amd64)
      aarch64/(mtoskrnl-hal-cpu-aarch64)
    fw/
      acpi/   (mtoskrnl-hal-fw-acpi)    # Includes MADT ISO parsing for IRQ overrides (22B)
      dt/     (mtoskrnl-hal-fw-dt)      # Consumes base_rtl::fdt (31A)
    plat/
      pc/     (mtoskrnl-hal-plat-pc)
      vm/     (mtoskrnl-hal-plat-vm)      # 16550/PL011 TX/RX early console (22B)
      rpi/    (mtoskrnl-hal-plat-rpi)

base/                           # Shared #![no_std] Layer 0 crates (zero external deps)
  abi/        (base-abi)         # MtStatus, syscall IDs, PT_NOTE tags, caps, flags
  bootabi/    (base-bootabi)    # BootInfo, BootMemoryRegion, MTDB bundle structs (30B)
  proto/      (base-proto)       # 7-byte LE wire codec, Qid, Stat, ReqCtx, Server trait
  rtl/        (base-rtl)         # phdr-only elf64 parser, fdt scanner (31A), lists
  ring/       (base-ring)        # isolated minimal-unsafe SPSC/MPSC rings (no deps)
  kabi/       (base-kabi)    # #[repr(C)] HostApi, DriverVtable, KDRV_ABI_VERSION

boot/                           # UEFI bootloaders -> bootx64.efi, bootaa64.efi
  efi/        (boot-efi)
  vid/        (boot-vid)

mtdll/                         # Sole runtime library -> mtos.dll
  dll/        (mtdll-dll)         # Composition root exporting mtos.h C ABI
  ldr/        (mtdll-ldr)     # ELF64 dynamic loader (DT_NEEDED, RELRO, TLS, LdrLoad)
  rt/         (mtdll-rt)      # Segregated-freelist heap, exit wrapper, init/fini, abort
  sys/        (mtdll-sys)     # Per-arch syscall trap stubs

sdk/                            # Compiled INTO apps/drivers (never into mtoskrnl.exe)
  std/        (sdk-std)         # Safe Rust wrapper over mtos.dll (M1 runtime)
  crt/        (sdk-crt)         # Optional C runtime shim targeting mtos.dll (M3)
  kdrv/       (sdk-kdrv)    # Safe wrapper over base-kabi + export_kdrv!
  udrv/       (sdk-udrv)    # Ring 3 driver server loop, Device from argv, Mmio/Dma
  draw/       (sdk-draw)        # Deferred (M3): client lib for \dev\draw, \dev\mouse

drv/                            # EXCLUDED out-of-tree workspace
  sys/                          # Ring 0 ELF64 sys-*.sys drivers
    fs/fat/   (sys-fat)         # M1: boot FAT32 + minimal MBR/GPT parser (23B)
    st/nvme/  (sys-nvme)
    st/ahci/  (sys-ahci)
    st/vblk/  (sys-virtio-blk)  # M1: VirtIO-PCI (amd64) & VirtIO-MMIO (aarch64) (31A)
    st/usbstor/(sys-usbstor)    # M2: USB mass storage BOT -> \srv\blk0 (Pi boot SSD)
    hid/ps2kbd/(sys-ps2kbd)     # M1 (amd64 only, boot=false): i8042 Set 1 -> \srv\kbd0 (22B)
    net/e1000/(sys-e1000e)      # Optional Ring 0 NIC
    net/vnet/ (sys-virtio-net)  # Optional Ring 0 NIC
    net/genet/(sys-bcmgenet)    # Optional Ring 0 RPi 4 NIC
    bus/pci/  (sys-pci)
    bus/xhci/ (sys-xhci)        # M2: xHCI -> \srv\usb0 (Pi VL805)
  usr/                          # Ring 3 ELF64 udrv-*.exe driver servers (M2+)
    fs/{exfat,iso}/
    st/sd/
    net/{e1000,vnet,genet,usb}/
    av/{gpu,aud}/
    hid/{kbd,mou}/              # M2: HID class drivers over \srv\usb0

usr/                            # User-space system executables -> *.exe
  sm/         (sm.exe)          # M1 -> C:\MTOS\Programs\sm.exe
  cmd/        (cmd.exe)         # M1 -> C:\MTOS\Programs\cmd.exe
  dial/       (dial.exe)        # M2: dial.exe proto!host!port, stdin out, replies to stdout
  wm/         (wm.exe)          # M3: Plan 9 rio-style window manager
  dns/        (dns.exe)         # M2+: \net\cs resolver
  tls/        (tls.exe)         # M2+: TLS proxy over \net\tcp\<id>\data
  util/{dir,type,copy,mount,bind,ps,ns,drvctl,fmt,chk}/ # -> C:\MTOS\Programs\util-*.exe

cfg/                            # Default configs: drivers.toml, net.toml, mounts, hosts
tgt/                            # amd64-unknown-mtos.json, aarch64-unknown-mtos.json, {krnl,dll,exe,sys}.ld
xtask/                          # Host build/validation CLI (runs with host std)
```

### 5.2 Canonical On-Disk Directory Layout (`C:\`)

Specified in full by `fsdir-design.md`.

| Path | Contents |
| :--- | :--- |
| `C:\EFI\BOOT\` | UEFI bootloaders (`BOOTX64.EFI`, `BOOTAA64.EFI`) — shared GPT FAT32 partition (**23B**) |
| `C:\MTOS\` | `mtoskrnl.exe` and `boot.bnd` (`MTDB` RAM boot bundle) |
| `C:\MTOS\Programs\` | Core OS executables (`sm.exe`, `cmd.exe`, `util-*.exe`), bound to `\bin\` |
| `C:\MTOS\Library\` | Shared runtime & libraries (`mtos.dll`, base `*.dll`), bound to `\lib\` |
| `C:\MTOS\Drivers\` | Loadable drivers (`sys-*.sys`, `udrv-*.exe`), bound to `\drv\` |
| `C:\MTOS\Config\` | Default Ring 3 configuration (`drivers.toml`, `mounts`, `net.toml`, `hosts`), bound to `\cfg\` |
| `C:\Programs\` | Third-party applications, one folder each |
| `C:\ProgramData\` | `Config\`, `Drivers\`, `Library\`: local overrides bound before the `C:\MTOS\` defaults |
| `C:\Home\` | Single-user personal files (`Documents\`, `Music\`) |

### 5.3 System-Wide Acyclic Crate Dependency Matrix

**Rule:** A crate MAY ONLY depend on crates listed in its `Allowed Internal Dependencies` column. **No cross-dependencies** between `mtoskrnl-sv-*` crates or sibling crates unless explicitly listed.

| Layer | Crate | Path | Allowed Internal Dependencies | `unsafe` Policy |
| :--- | :--- | :--- | :--- | :--- |
| **0a** | `base-abi` | `base/abi` | *(none)* | `#![forbid(unsafe_code)]` |
| **0a** | `base-bootabi` | `base/bootabi` | *(none)* | `#![forbid(unsafe_code)]` |
| **0a** | `base-ring` | `base/ring` | *(none)* (**33A**) | Minimal audited (`SAFETY.md`) |
| **0b** | `base-proto` | `base/proto` | `base-abi` | `#![forbid(unsafe_code)]` |
| **0b** | `base-rtl` | `base/rtl` | `base-abi` | `#![forbid(unsafe_code)]` |
| **0b** | `base-kabi` | `base/kabi` | `base-abi` | Minimal audited (raw C ptr types) |
| **0c** | `mtoskrnl-hal-core` | `mtoskrnl/hal/core` | `base-abi`, `base-bootabi` | Minimal audited (`unsafe fn` traits) |
| **0d** | `mtoskrnl-hal-cpu-{amd64,aarch64}` | `mtoskrnl/hal/cpu/*` | `mtoskrnl-hal-core`, `base-bootabi`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **0d** | `mtoskrnl-hal-fw-{acpi,dt}` | `mtoskrnl/hal/fw/*` | `mtoskrnl-hal-core`, `base-bootabi`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **0d** | `mtoskrnl-hal-plat-{pc,vm,rpi}` | `mtoskrnl/hal/plat/*` | `mtoskrnl-hal-core`, `base-bootabi`, `base-abi`, matching `fw/*` (`rpi`: also `mtoskrnl-hal-cpu-aarch64`) | Minimal audited (`SAFETY.md`) |
| **0e** | `mtoskrnl-hal` | `mtoskrnl/hal` | `mtoskrnl-hal-core`, the target's `cpu/*` and `fw/*`, `mtoskrnl-hal-plat-vm`, `mtoskrnl-hal-plat-rpi` (aarch64), `base-bootabi`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **1a** | `mtoskrnl-ke-vm` | `mtoskrnl/ke/vm` | `mtoskrnl-hal-core`, `base-bootabi`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **1b** | `mtoskrnl-ke-ts` | `mtoskrnl/ke/ts` | `mtoskrnl-ke-vm`, `mtoskrnl-hal-core`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **2a** | `mtoskrnl-mm` | `mtoskrnl/mm` | `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `mtoskrnl-hal-core`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **2b** | `mtoskrnl-msg` | `mtoskrnl/msg` | `base-proto`, `base-ring`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **2c** | `mtoskrnl-ns` | `mtoskrnl/ns` | `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **2d** | `mtoskrnl-ps` | `mtoskrnl/ps` | `mtoskrnl-ns`, `mtoskrnl-msg`, `mtoskrnl-mm`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `mtoskrnl-hal`, `mtoskrnl-hal-core`, `base-proto`, `base-abi`, `base-rtl` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-drv` | `mtoskrnl/drv` | `base-kabi`, `mtoskrnl-mm`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `mtoskrnl-hal`, `mtoskrnl-hal-core`, `mtoskrnl-msg`, `base-proto`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **3** | `mtoskrnl-sv-srv` | `mtoskrnl/sv/srv` | `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-proc` | `mtoskrnl/sv/proc` | `mtoskrnl-ps`, `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-env` | `mtoskrnl/sv/env` | `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-vol` | `mtoskrnl/sv/vol` | `mtoskrnl-ns`, `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-dev` | `mtoskrnl/sv/dev` | `mtoskrnl-msg`, `base-proto`, `mtoskrnl-ke-ts`, `mtoskrnl-hal-core`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-dt` | `mtoskrnl/sv/dt` | `mtoskrnl-msg`, `base-proto`, `mtoskrnl-hal-core`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-pipe` | `mtoskrnl/sv/pipe` | `mtoskrnl-msg`, `base-proto`, `base-ring`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `mtoskrnl-sv-net` | `mtoskrnl/sv/net` | `mtoskrnl-msg`, `base-proto`, `base-ring`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`, `base-abi` (+ **`smoltcp`** Option Y) | `#![forbid(unsafe_code)]` *(deps audited)* |
| **4** | `mtoskrnl-ex` | `mtoskrnl/ex` | All `mtoskrnl/*` + `base/*` | Minimal audited (entry/init only) |
| **Boot** | `boot-vid` | `boot/vid` | `base-bootabi` | Minimal audited (`SAFETY.md`) |
| **Boot** | `boot-efi` | `boot/efi` | `boot-vid`, `base-bootabi`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `mtdll-sys` | `mtdll/sys` | `base-abi` | Minimal audited (asm trap stubs) |
| **DLL** | `mtdll-rt` | `mtdll/rt` | `mtdll-sys`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `mtdll-ldr` | `mtdll/ldr` | `mtdll-sys`, `mtdll-rt`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `mtdll-dll` | `mtdll/dll` | `mtdll-ldr`, `mtdll-rt`, `mtdll-sys`, `base-abi` | Minimal audited (C exports) |
| **SDK** | `sdk-std` | `sdk/std` | `base-abi` (links `mtos.dll` at runtime) | Minimal audited (FFI shim only) |
| **SDK** | `sdk-kdrv` | `sdk/kdrv` | `base-kabi`, `base-proto`, `base-abi` | Minimal audited (FFI shim only) |
| **SDK** | `sdk-udrv` | `sdk/udrv` | `sdk-std`, `base-proto`, `base-ring`, `base-abi` | Minimal audited (MMIO/DMA shim) |
| **Out** | `sys-*` (`drv/sys/*`) | Excluded workspace | `sdk-kdrv`, `base-kabi`, `base-proto`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **Out** | `udrv-*` (`drv/usr/*`) | Excluded workspace | `sdk-udrv`, `sdk-std`, `base-proto`, `base-ring`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **User** | `sm.exe`, `cmd.exe`, `util-*` | `usr/*` | `sdk-std`, `base-abi` (+ `base-proto` if needed) | `#![forbid(unsafe_code)]` |

*For kernel-internal cycle-breaking trait hooks wired in `mtoskrnl/ex`, see `mtoskrnl-design.md`.*

---

## 6. Safe-Rust-First Policy & `unsafe` Governance

### 6.1 Required Crate-Level Lints

* **Default crates** (`#![forbid(unsafe_code)]`):
  ```rust
  #![no_std]
  #![forbid(unsafe_code)]
  ```
* **Authorized `unsafe` crates** (`base-ring`, `mtoskrnl-hal-core*`, `mtoskrnl-ke-ts`, `mtoskrnl-ke-vm`, `mtoskrnl-mm`, `mtoskrnl-drv`, `mtoskrnl-ex`, `boot/*`, `mtdll/*`, `sdk/*`, `drv/*`):
  ```rust
  #![no_std]
  #![deny(unsafe_op_in_unsafe_fn)]
  #![deny(clippy::undocumented_unsafe_blocks)]
  #![deny(clippy::missing_safety_doc)]
  ```

### 6.2 Three-Tier Safety Documentation Requirement

Every crate containing `unsafe` **MUST** provide:
1. **`// SAFETY:`** comment immediately before every `unsafe { ... }` block and `unsafe impl`, stating *why* each invariant holds at that call site.
2. **`# Safety`** doc section on every `unsafe fn` and `unsafe trait`, listing preconditions the caller must satisfy.
3. **`SAFETY.md`** in the crate root summarizing: (a) why `unsafe` cannot be avoided, (b) the exact modules allowed to contain `unsafe`, and (c) invariants guarding aliasing, lifetime, alignment, IRQL, and DMA/MMIO teardown.

### 6.3 `unsafe` Audit Matrix

| Scope | `unsafe` Permitted? | Required Safety Mechanism |
| :--- | :--- | :--- |
| `base/{abi,bootabi,proto,rtl}`, `mtoskrnl/{msg,ns,ps}`, `mtoskrnl/sv/*` (incl. `pipe`, `net`), `usr/*` | **NO** (`forbid`) | Safe bounds-checked Rust only. Third-party `smoltcp` + transitives (Option Y) audited explicitly via `cargo xtask check-safety` (**24A**). |
| `base/ring` (`base-ring`) | Yes (isolated) | Atomic `Acquire`/`Release` ordering, single-snapshot head/tail index reads before masking, power-of-two size checks, `SAFETY.md`. |
| `mtoskrnl/hal/*` | Yes (isolated) | Typed `PhysAddr`/`VirtAddr`, `Irql` LIFO restore, nested `with_user_access` (SMAP/PAN + lower-half VA bounds + fault-fixup table), `SAFETY.md`. |
| `mtoskrnl/ke/{ts,vm}`, `mtoskrnl/mm` | Yes (isolated) | Non-blocking kernel heap, global lock-rank assertions (**5A**), PFN refcounts, bounce buffers for async I/O (**17A**), `SAFETY.md`. |
| `mtoskrnl/drv`, `base/kabi`, `sdk/kdrv` | Yes (isolated) | `#[repr(C)]` boundary, `DriverId` resource tracker, scoped port I/O allowlist (**22B**), 5-step quiesce before unmap, `SAFETY.md`. |
| `mtoskrnl/ex` | Entry/boot only | Static Phase 0/1 wiring; delegate all logic to safe submodules. |
| `mtdll/{sys,rt,ldr,dll}`, `sdk/{std,udrv}` | FFI/asm/loader only | Validated ELF64 phdrs, $\text{W} \oplus \text{X}$ protection, `MtBuf`/`MtMutBuf` checked slice reconstruction, `SAFETY.md`. |
| `drv/sys/*`, `drv/usr/*` | MMIO/DMA/IRQ only | Scoped `HostApi` (`sys-*.sys`) or `MTOS_CAP_HW_ACCESS`-gated BAR/DMA mappings (`udrv-*.exe`, **32A**), `SAFETY.md`. |

---

## 7. Binary Container & Linking Contract (ELF64)

### 7.1 Unified Rules for All Extensions

All binaries are **little-endian ELF64 `ET_DYN`** (`EI_CLASS = ELFCLASS64 (2)`, `EI_DATA = ELFDATA2LSB (1)`, `e_type = ET_DYN (3)`). File extensions are semantic conventions only; loaders **MUST** trust `PT_NOTE`, never the extension.

| Property | `mtoskrnl.exe` (Kernel) | `*.exe` (Apps & Ring 3 Drv) | `*.dll` (Shared Libs, `mtos.dll`) | `sys-*.sys` (Ring 0 Drv) |
| :--- | :--- | :--- | :--- | :--- |
| **Privilege** | Ring 0 / EL1 | Ring 3 / EL0 | Ring 3 / EL0 | Ring 0 / EL1 |
| **Loader** | `boot/efi` | `mtoskrnl-mm` + `mtdll-ldr` | `mtdll-ldr` (`Ldr*`) | `mtoskrnl-drv` |
| **Entry** | `e_entry` (rel to link base `0`) | `e_entry` (called by `LdrInitializeThunk`) | Optional `DT_INIT_ARRAY`/`DT_FINI_ARRAY` | `entry_offset` inside `PT_NOTE` (`mt_driver_entry`) |
| **`DT_NEEDED`** | **FORBIDDEN** (zero) | Allowed (e.g., `mtos.dll`) | Allowed (`mtos.dll` has **none**) | **FORBIDDEN** (zero) |
| **`DT_SONAME`** | None | None | Exact file name (`mtos.dll`, **no `lib*.so`**) | None |
| **Relocations** | `DT_RELA`, **`RELATIVE` only** | `DT_RELA`: `RELATIVE`, `GLOB_DAT`, `JUMP_SLOT`, `64`, static TLS | Same as `*.exe` (no `PT_TLS` in `LdrLoad` DLLs in M1, **27A**) | `DT_RELA`, **`RELATIVE` only** |
| **`PT_TLS`** | **FORBIDDEN** | Allowed | Allowed in startup deps; **FORBIDDEN** in `LdrLoad` (M1) | **FORBIDDEN** |
| **`DT_INIT_ARRAY`** | **FORBIDDEN** | Allowed | Allowed | **FORBIDDEN** |
| **`PT_GNU_RELRO`** | N/A | Required (`-z now -z relro`) | Required (`-z now -z relro`) | N/A |
| **`PT_NOTE` kind** | **`MT_KIND_KRNL = 4`** (**25A**) | `MT_KIND_EXE = 1` | `MT_KIND_DLL = 2` | `MT_KIND_SYS = 3` |

`PT_INTERP` is unused (`mtoskrnl-mm` always maps the kernel-cached `mtos.dll` section into every new process).

### 7.2 `PT_NOTE` Metadata Format (Vendor `"MTOS"`)

Emitted in a dedicated `.mtnote` / `.mtdrv` section mapped into a `PT_NOTE` segment. Standard ELF64 note header:
* `namesz: u32 = 5` (exact length of `"MTOS\0"`, including the NUL byte).
* `descsz: u32` (byte length of `desc`, unpadded).
* `n_type: u32`.
* `name: [u8; 8] = *b"MTOS\0\0\0\0"` (5 bytes padded to 4-byte alignment).
* `desc: [...]` (padded to 4-byte alignment; all integer fields **packed little-endian**—decode via `from_le_bytes`, never `#[repr(C)]` pointer cast).

Defined `n_type` tags (`base/abi`):
* **`0x4D54_0001` (`MT_KIND_EXE`):** `abi_version: u32` (`1`), `flags: u32` (bit 0 = driver server hint, bit 1 = console hint).
* **`0x4D54_0002` (`MT_KIND_DLL`):** `abi_version: u32` (`1`), `flags: u32`.
* **`0x4D54_0003` (`MT_KIND_SYS`):**
  * offset `0`: `kdrv_abi_version: u32` (MUST equal `KDRV_ABI_VERSION = 1`).
  * offset `4`: `entry_offset: u64` (**packed unaligned LE**; offset from mapped image base to `mt_driver_entry`; emitted by `tgt/sys.ld` between the driver's `.mtdrv.head` and `.mtdrv.tail`, not a plain Rust `const`; MUST fall inside a `PF_R | PF_X` `PT_LOAD` segment).
  * offset `12`: `flags: u32` (reserved `0` in M1).
  * offset `16`: `name_len: u16` + UTF-8 driver name bytes (no NUL).
* **`0x4D54_0004` (`MT_KIND_KRNL`, 25A):** `boot_abi_version: u32` (`1`), `flags: u32` (reserved `0` in M1).

### 7.3 `base_rtl::elf64` Phdr-Only Validation Checklist

`base_rtl::elf64` (`#![no_std]`, `#![forbid(unsafe_code)]`) parses **program headers (`phdr`) only** and **MUST ignore section headers (`shdr`)** so stripped binaries load identically. Before returning a parsed image descriptor, it **MUST** verify:

1. `bytes.len() >= 64` and magic `== [0x7f, b'E', b'L', b'F']`.
2. `EI_CLASS == 2` (64-bit), `EI_DATA == 1` (little-endian), `EI_VERSION == 1`, `e_type == 3` (`ET_DYN`).
3. `e_machine` matches caller's expected architecture (`62` for `amd64`, `183` for `aarch64`).
4. `e_phentsize >= 56` and `e_phoff + e_phnum * e_phentsize <= bytes.len()` (checked math).
5. Every `PT_LOAD` satisfies:
   * `p_filesz <= p_memsz`.
   * `p_offset + p_filesz <= bytes.len()` (checked math).
   * `p_vaddr + p_memsz` does not overflow `u64` (checked math).
   * `p_vaddr % 4096 == p_offset % 4096`.
   * **Strict $\text{W} \oplus \text{X}$:** reject if `(p_flags & (PF_W | PF_X)) == (PF_W | PF_X)`.
   * No two `PT_LOAD` segments overlap in virtual address range (even with identical permissions), nor share a 4 KiB page with conflicting permissions.
6. If `PT_GNU_STACK` is present, `(p_flags & PF_X) == 0` (non-executable stack).
7. Any `PT_DYNAMIC` and `PT_NOTE` segment MUST have checked bounds within the file (`p_offset + p_filesz <= bytes.len()`) and (for `PT_DYNAMIC`) within a readable `PT_LOAD` segment.
8. Only `DT_RELA` relocations are accepted; reject `DT_REL`, `DT_RELR`, and `DT_TEXTREL`.
9. For `MT_KIND_EXE` and `MT_KIND_KRNL`, `e_entry` MUST fall inside a `PF_R | PF_X` `PT_LOAD` segment.
10. At least one valid `"MTOS\0"` (`namesz == 5`) `PT_NOTE` matching the caller's exact expected `MT_KIND_*` exists.

### 7.4 Target & Linker Flags (`tgt/`)

* **Common:** `"relocation-model": "pic"`, `-z separate-code`, `-z max-page-size=4096`, `-z noexecstack`.
* **User mode (`*.exe`, `*.dll`):** `-z now`, `-z relro`, `PT_TLS` supported (except `LdrLoad` DLLs in M1, **27A**).
* **Kernel & `sys-*.sys`:** `"disable-redzone": true` (mandatory on `amd64` Ring 0), `"panic-strategy": "abort"`, SIMD/FP disabled unless HAL saves/restores FP state explicitly. Assert zero undefined external symbols (`-z defs`), zero `DT_NEEDED`, no `PT_TLS`, and no `DT_INIT_ARRAY`. Out-of-tree `sys-*.sys` drivers statically provide `compiler_builtins` (`memcpy`/`memset`/`memmove`) and a `#[panic_handler]` (logging via `HostApi::log` without unwinding).

---

## 8. Protocol Specification: `base-proto` (`base/proto`)

### 8.1 Constants & Wire Framing (1A)

* **Byte order:** Little-endian everywhere.
* **Header (7 bytes):** `size: u32` (total bytes including the 7-byte header) | `msg_type: u8` | `tag: u16`.
* **Constants:** `PROTO_VERSION = "MTOS-1.0"`, `HEADER_LEN = 7`, `DEFAULT_MSIZE = 65_536`, `MAX_MSIZE = 1_048_576` (1 MiB), `NO_TAG = 0xFFFF`, `NO_FID = 0xFFFF_FFFF`.
* **Negotiation & chunking:** `mtoskrnl-msg` automatically executes `Tversion`/`Rversion` on channel attach. Callers MUST chunk reads/writes exceeding the negotiated `iounit` (where `iounit == 0` means `msize - 23`).
* **`[str]` encoding:** `len: u16` followed by `len` UTF-8 bytes; **MUST NOT** contain NUL bytes (`0x00`).
* **`[bytes]` encoding:** `len: u16` followed by `len` raw bytes.
* **`[bytes4]` encoding:** `len: u32` followed by `len` raw bytes.
* **`Qid` wire encoding (13 bytes packed):** `kind: u8` | `version: u32` | `path: u64`.
  * `kind` flags: `QID_FILE = 0x00`, `QID_RING = 0x08`, `QID_EXCL = 0x20`, `QID_APPEND = 0x40`, `QID_DIR = 0x80`.
* **`Stat` wire encoding (20A, min 37 bytes):**
  * `len: u16` (total byte length of the `Stat` record **including** this 2-byte `len` field) | `qid[13]` | `mode[4]` | `size[8]` | `mtime_ns[8]` | `name[str]`.
  * `qid.kind` is the single source of truth for entry kind (duplicate `kind` byte removed).
  * `mode[4]` bits (single-user flags): bit 0 = readable, bit 1 = writable, bit 2 = executable, bit 3 = readonly-volume, bit 4 = hidden, bit 5 = system (upper bits reserved `0`).
  * Decoders skip unknown trailing bytes between `name` end and `len` for forward compatibility.
  * Directory `Tread` MUST start at `offset == 0` or an exact `Stat` record boundary (otherwise return `MTOS_ERR_INVALID_ARG`).
  * `Twstat` unset sentinels (leave field unchanged): `qid` ignored, `mode = u32::MAX`, `size = u64::MAX`, `mtime_ns = u64::MAX`, `name = ""`.
* **In-memory `Stat` (`base/proto`):** owns its name inline (`name: [u8; 255]` + `name_len`), so `STAT_NAME_MAX = 255` UTF-8 bytes; longer names are rejected. `Twalk` carries at most `MAXWELEM = 16` names, and `WalkResult` is `{ nwqid: u16, wqid: [Qid; 16] }`.
* **Bounds rule:** Decoder **MUST** reject any message with `size < HEADER_LEN`, `size > min(buf.len(), negotiated_msize)`, trailing unconsumed bytes, or overflowed length arithmetic.

### 8.2 Message Table

Even IDs are client-to-server `T`-requests; odd IDs are server-to-client `R`-replies. *(IDs `102`/`103` are intentionally omitted/reserved because MtOS has no multi-user `Tauth`/`Rauth`.)*

| `MsgType` | ID | Payload Format | Notes |
| :--- | :--- | :--- | :--- |
| `Tversion` / `Rversion` | 100 / 101 | `msize[4] version[str]` | MUST use `tag == NO_TAG`. Negotiates `min(client, server, MAX_MSIZE)`. |
| `Tattach` / `Rattach` | 104 / 105 | `fid[4] attach_args[bytes]` -> `qid[13]` | Binds root of server tree to `fid`. |
| `Rerror` | 107 | `status[4] (MtStatus) diag[str]` | Error reply for any `T`-request using the same `tag`. |
| `Tflush` / `Rflush` | 108 / 109 | `old_tag[2]` -> `()` | Requests abort of in-flight `old_tag`. **`old_tag` MUST settle (normal reply or `Rerror(MTOS_ERR_CANCELLED)`) before `Rflush` is sent** (**20A**). |
| `Twalk` / `Rwalk` | 110 / 111 | `fid[4] new_fid[4] nwname[2] wname[str]*` -> `nwqid[2] wqid[13]*` | Pre-split by `mtoskrnl-ns` (zero `\`, `/`, `.`, `..`). `nwname == 0` clones `fid` into `new_fid`. If `nwname > 0 && nwqid == 0`, return `Rerror(MTOS_ERR_NOT_FOUND)`. On partial walk (`0 < nwqid < nwname`), `new_fid` remains unbound. |
| `Topen` / `Ropen` | 112 / 113 | `fid[4] mode[1]` -> `qid[13] iounit[4]` | `mode`: `0=R, 1=W, 2=RW, 0x10=TRUNC, 0x20=APPEND`. `iounit == 0` means `msize - 23`. |
| `Tcreate` / `Rcreate` | 114 / 115 | `fid[4] name[str] mode[1] kind[1]` -> `qid[13] iounit[4]` | Creates child under dir `fid` and mutates `fid` to the new entry (9P2000). `mtoskrnl-ns` clones `dir_fid` first so `MtCreate` preserves caller's `dir_fid` (**19A**). Allowed `kind`: `QID_FILE`, `QID_DIR` (reject unsupported bits). |
| `Tread` / `Rread` | 116 / 117 | `fid[4] offset[8] count[4]` -> `data[bytes4]` | `data.len() == 0` signals EOF. Directory reads return packed length-prefixed `Stat` records. |
| `Twrite` / `Rwrite` | 118 / 119 | `fid[4] offset[8] data[bytes4]` -> `count[4]` | If `fid` was opened with `APPEND` (`0x20`), server ignores `offset` and appends atomically at EOF. Returns bytes written. |
| `Tclunk` / `Rclunk` | 120 / 121 | `fid[4]` -> `()` | Releases `fid` on server. Always valid once `fid` exists. |
| `Tremove` / `Rremove` | 122 / 123 | `fid[4]` -> `()` | Removes entry and **always clunks `fid` even on error**. |
| `Tstat` / `Rstat` | 124 / 125 | `fid[4]` -> `stat[Stat]` | Returns length-prefixed `Stat`. |
| `Twstat` / `Rwstat` | 126 / 127 | `fid[4] stat[Stat]` -> `()` | Updates mutable metadata (rename/truncate/mtime); unset fields use sentinels above. |
| `Tshutdown` / `Rshutdown` | 128 / 129 | `fid[4] how[1]` -> `()` | Half-close: `1 = Read`, `2 = Write`, `3 = Both`. Used by `\pipe\` and `\net\tcp\`. |
| `Tring` / `Rring` | 130 / 131 | `fid[4] tx_bytes[4] rx_bytes[4]` -> `section_id[8] flags[4]` | Requests shared `base-ring` section for high-throughput bulk I/O. Mapped via `MtMapRing` (**14A**). |

### 8.3 Unified `Server` Trait (`base/proto`, Decision 20A)

`mtoskrnl-msg` allocates channel-unique `server_fid: u32`s on behalf of each client (recording the owner) and maps async `(client, tag)` into channel-unique `server_tag: u16` (up to 65,534 concurrent in-flight requests per channel). Every method receives `ReqCtx { client, tag }` so servers such as `\env\` and `\vol\` know caller identity without out-of-band state:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReqCtx {
    pub client: ClientId,
    pub tag: u16,
}

pub trait Server {
    fn version(&mut self, ctx: ReqCtx, msize: u32, version: &str) -> Result<(u32, &str), MtStatus>;
    fn attach(&mut self, ctx: ReqCtx, fid: u32, attach_args: &[u8]) -> Result<Qid, MtStatus>;
    fn flush(&mut self, ctx: ReqCtx, old_tag: u16) -> Result<(), MtStatus>;
    fn walk(&mut self, ctx: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus>;
    fn open(&mut self, ctx: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus>;
    fn create(&mut self, ctx: ReqCtx, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), MtStatus>;
    fn read(&mut self, ctx: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus>;
    fn write(&mut self, ctx: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus>;
    fn stat(&mut self, ctx: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus>;
    fn wstat(&mut self, ctx: ReqCtx, fid: u32, stat: &Stat) -> Result<(), MtStatus>;
    fn remove(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus>;
    fn clunk(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus>;
    fn shutdown(&mut self, _ctx: ReqCtx, _fid: u32, _how: u8) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }
    fn attach_ring(&mut self, _ctx: ReqCtx, _fid: u32, _tx: u32, _rx: u32) -> Result<(u64, u32), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }
}
```

---

## 9. Namespace Model (Conceptual Overview)

MtOS exposes a unified virtual hierarchy rooted at `\` alongside classic Windows drive-letter roots (`A:`–`Z:`):

* **Separator:** Canonical backslash (`\`). Forward slash `/` is rejected (`MTOS_ERR_INVALID_ARG`); POSIX `/` roots and NT UNC paths (`\\server\share`) are forbidden.
* **Hybrid Case Rule (2A):** ASCII case-insensitive for `\` mount prefixes and `A:`–`Z:` drive roots; backing servers control case sensitivity below the mount point. `ProcessIoState::cwd` preserves original case (**19A**).
* **Shared vs Per-Process State (19A):** `MountTable` is refcounted and shareable (`MTOS_NS_SHARE`), cloned (`MTOS_NS_COPY`), or empty (`MTOS_NS_CLEAN`); `FidTable`, `cwd`, and `drive_cwds` always belong to per-process `ProcessIoState`.
* **Snapshot Bind Semantics:** `MtBind` snapshots the resolved `(server, cloned_root_fid, root_qid)` at bind time rather than creating a dynamic symlink.
* **Union Directories:** Multiple servers mounted at one prefix support `Replace`, `Before`, `After`, and optional `MTOS_BIND_CREATE` flag (`MCREATE` rule) selecting the target for `MtCreate`.

*For `MountTable` / `ProcessIoState` structs, the exact 5-step resolution algorithm, and the initial boot namespace table, see `mtoskrnl-design.md`.*

---

## 10. Runtime & C ABI Specification: `mtos.dll` (`mtdll/`)

`mtos.dll` is mapped copy-on-write from a cached kernel section into **every** Ring 3 process. It has **zero `DT_NEEDED` dependencies**.

### 10.1 Canonical C ABI (`mtos.h`, `MTOS_API_VERSION = 1`)

* **Canonical `MtStatus` codes (`base/abi`, `u32`):** `MTOS_OK = 0`, `MTOS_ERR_INVALID_ARG = 1`, `MTOS_ERR_NOT_FOUND = 2`, `MTOS_ERR_NOT_DIR = 3`, `MTOS_ERR_IS_DIR = 4`, `MTOS_ERR_ACCESS = 5`, `MTOS_ERR_BUSY = 6`, `MTOS_ERR_EXISTS = 7`, `MTOS_ERR_NO_MEM = 8`, `MTOS_ERR_IO = 9`, `MTOS_ERR_BROKEN_PIPE = 10`, `MTOS_ERR_TIMEOUT = 11`, `MTOS_ERR_CANCELLED = 12`, `MTOS_ERR_UNSUPPORTED = 13`, `MTOS_ERR_BAD_FORMAT = 14`, `MTOS_ERR_ABI_MISMATCH = 15`, `MTOS_ERR_UNLOADING = 16`, `MTOS_ERR_WOULD_BLOCK = 17`, `MTOS_ERR_BUFFER_TOO_SMALL = 18`.
* **Syscall IDs (`base/abi`):** `MTOS_SYS_*`, numbered from `1` in `mtos.h` declaration order over the calls that trap (`MTOS_SYS_BIND = 1` … `MTOS_SYS_SYNC_DMA = 43`). `Ldr*`, `MtHeap*` and `MtGetStartupInfo` stay inside `mtos.dll`; `MtAbort` uses `MTOS_SYS_EXIT_PROCESS`. `0` is invalid.
* **Timeout convention:** `timeout_ns == 0` means non-blocking poll; `timeout_ns == UINT64_MAX` means wait indefinitely.
* **Capability flags (`cap_mask`, 16A):** `MTOS_CAP_LOAD_DRV = 1u << 0`, `MTOS_CAP_MOUNT = 1u << 1`, `MTOS_CAP_SPAWN = 1u << 2`, `MTOS_CAP_HW_ACCESS = 1u << 3`, `MTOS_CAP_ALL = 0x0Fu`. Effective child caps = `parent.cap_mask & requested_cap_mask` (drop-only).
* **Namespace inheritance flags (`ns_flags`):** `MTOS_NS_SHARE = 0`, `MTOS_NS_COPY = 1`, `MTOS_NS_CLEAN = 2`.
* **Bind mode flags:** `MTOS_BIND_REPLACE = 0`, `MTOS_BIND_BEFORE = 1`, `MTOS_BIND_AFTER = 2`, OR-able with `MTOS_BIND_CREATE = 0x10` (`MCREATE` union-dir create flag).
* **Pipe flags:** `MTOS_PIPE_STREAM = 0`, `MTOS_PIPE_MSG = 1`.
* **Driver flags:** `MtLoadDriver` needs `MTOS_CAP_LOAD_DRV` and takes the driver's allowed I/O ports as little-endian `u16`s in `ports`; `MtUnloadDriver` needs it too and takes `MTOS_UNLOAD_FORCE = 1` in `flags`.
* **Hardware access (32A):** `MtMapDevice`, `MtAllocDma` and `MtSyncDma` need `MTOS_CAP_HW_ACCESS`, else `MTOS_ERR_ACCESS`. `MtMapDevice` maps `len` bytes of device registers at page-aligned `phys` read-write and uncached, refusing (`MTOS_ERR_ACCESS`) any range touching RAM in the boot memory map. `MtAllocDma` maps `len` bytes of zeroed, physically contiguous memory below `max_phys` (and below the platform's DMA limit) read-write and cached, giving its physical address. Both go away with `MtUnmapView` or the process. `MtSyncDma(addr, len, to_device)` cleans (`1`) or invalidates (`0`) the caches over the caller's DMA memory, for devices that do not snoop them; elsewhere it is `MTOS_ERR_INVALID_ARG`. Without an IOMMU a device keeps writing wherever it was told: a driver stops it before freeing its DMA memory.
* **Protection flags (`prot`):** `MTOS_PROT_READ = 1`, `MTOS_PROT_WRITE = 2`, `MTOS_PROT_EXEC = 4`; `READ` required, `WRITE | EXEC` rejected.
* **Trap ABI (`amd64`):** `rax` = `MTOS_SYS_*`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (a `MtStr`/`MtBuf` takes two), `MtStatus` in `rax`; a call needing more than six words passes one pointer to an argument struct (`MTOS_SYS_CREATE`: `MtCreateArgs`).
* **Futex flags (18A):** `MTOS_WAIT_PRIVATE = 0`, `MTOS_WAIT_SHARED = 1` (reserved; returns `MTOS_ERR_UNSUPPORTED` in M1).
* **Entry signature:** `typedef int32_t (*MtEntryFn)(const MtStartupInfo* info);`.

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

*Note:* `MtGetRandom` answers `MTOS_ERR_UNSUPPORTED` on a machine with no entropy source the kernel drives (aarch64 without `RNDR`, such as the Pi's Cortex-A72). `MtExitProcess` is a `mtdll-rt` wrapper running `DT_FINI_ARRAY` in reverse order before issuing the raw kernel exit trap (**28A**). `MtQueryTime` accepts `NULL` for either out-pointer. `MtStat` / `MtGetCwd` return `MTOS_ERR_BUFFER_TOO_SMALL` and write the required byte length to `*out_len` when `out` is too small.

### 10.2 `LdrInitializeThunk` Startup Sequence (`mtdll/ldr`)

See `mtdll-design.md` §4.3 for full bootstrap invariants (no GOT/static-pointer accesses or `PT_TLS` inside `mtdll-*` before Step 2; pre-seed `mtos.dll` in module registry before Step 3; `\lib\`-only search per **27A**).

---

## 11. User-Space Architecture (`usr/*`)

### 11.1 `sm.exe`, `\cfg\drivers.toml` & `\cfg\mounts` (3A / 22B / 33A)

`sm.exe` (`C:\MTOS\Programs\sm.exe`, `#![no_std]` + `sdk-std`, `#![forbid(unsafe_code)]`) is the first Ring 3 process and sole configuration parser (TOML is parsed strictly in Ring 3):

```toml
[driver.virtio_blk]
path = "\\drv\\sys-virtio-blk.sys"
ring = "kernel"
match = { pci_class = "01:00:00" }
srv = "blk0"
boot = true

[driver.fat_boot]
path = "\\drv\\sys-fat.sys"
ring = "kernel"
srv = "fat0"
boot = true

[driver.ps2kbd]
path = "\\drv\\sys-ps2kbd.sys"
ring = "kernel"
arch = "amd64"
srv = "kbd0"
boot = false

[driver.usb_xhci]
path = "\\drv\\sys-xhci.sys"
ring = "kernel"
arch = "aarch64"
match = { pci_class = "0C:03:30" }
srv = "usb0"
boot = true

[driver.usb_kbd]
path = "\\drv\\udrv-kbd.exe"
ring = "user"
arch = "aarch64"
mount = true
srv = "kbd1"
boot = false
```

`\cfg\mounts` uses simple line-based entries (`<drive_or_prefix> <srv_name> <mode> [attach_args]`, `#` comments, blank lines ignored), e.g.:
```text
# The microSD card, from udrv-sd.exe and a second sys-fat.sys.
D:\ fat1 replace
```

After kernel Phase 1 hands off to `C:\MTOS\Programs\sm.exe`:
1. Binds `C:\MTOS\Config\` and `C:\ProgramData\Config\` (`MTOS_BIND_BEFORE | MTOS_BIND_CREATE`) onto `\cfg\`, likewise `\drv\`, and `C:\MTOS\Programs\` onto `\bin\`, then parses `\cfg\drivers.toml`, `\cfg\net` and `\cfg\mounts` (`\cfg\net.toml` is M3).
2. **Skips** `boot = true` entries (already loaded by Phase 1 from `boot.bnd`) and entries whose optional `arch` does not match the running architecture (**33A**).
3. Loads non-boot `sys-*.sys` drivers (such as `sys-ps2kbd.sys` on `amd64`, **22B**) by opening their read-only `MtFid` and calling `MtLoadDriver(sys_fid, cfg, ports, &mut id)` (`ports`: the little-endian `u16` I/O ports from the entry's `ports = [...]`, e.g. `0x60`/`0x64`). If `sys-ps2kbd.sys` returns `MTOS_ERR_NOT_FOUND`/`MTOS_ERR_UNSUPPORTED` on headless hardware, log and continue.
4. Spawns Ring 3 `udrv-*.exe` drivers (`ring = "user"`) with `MTOS_NS_CLEAN` namespaces and tight `cap_mask` (`MTOS_CAP_HW_ACCESS` only with `hw = true`, `MTOS_CAP_MOUNT` only with `mount = true`, else none, **16A** / **32A**). A clean namespace holds only `\srv\` (which a driver with `mount = true` can mount from, to be a client of another server), so sm passes what the driver needs as arguments, `sdk_udrv::Device::from_args` reading them back: `srv=<srv>`, then for `match = { dt = "<compatible>" }` the first such device in `\dev\dt` as one `reg=<addr>,<len>` per window, one `irq=<intid>` per interrupt and `mac=<hex>` if it has a `local-mac-address`, then the words of `cfg`. It waits up to 5 s for the driver to post `\srv\<srv>` (or exit) before going on, so `\cfg\mounts` can mount it, and keeps the drivers' handles for the session. Entries load in file order, Ring 0 and Ring 3 alike, so a `sys-*.sys` can follow the Ring 3 server it opens (`fat_sd` after `udrv-sd.exe`).
5. Writes each line of `\cfg\net` (`#` comments and blank lines skipped) to `\net\ipifc` as it is, e.g. `add ether0 10.0.2.15/24 10.0.2.2` (the shipped one is QEMU's user networking: change it for a real network).
6. Mounts secondary volumes (`D:\`, `E:\`) from `\cfg\mounts`. Restarting crashed Ring 3 servers is deferred.
7. Prints `sm: starting C:\MTOS\Programs\cmd.exe`, launches it and waits via `MtWaitProcess`.

*`sdk-udrv` (`sdk/udrv`):* a Ring 3 driver is an `sdk_std::exe!` program, `#![forbid(unsafe_code)]`; `sdk-udrv` holds the unsafe code. `Device::from_args()` reads back what sm passed (`srv`, `reg`, `irq`, the rest as `cfg`). `Mmio::map(phys, len)` maps a register window (any alignment, whole pages underneath) with bounds-checked volatile `read32`/`write32`/`read8`/`write8`; `Dma::alloc(len, max_phys)` gives a block with `phys()`, volatile `read32`/`write32`, `read`/`write` copies and `sync_to_device`/`sync_from_device`; both unmap on drop. `serve(name, &mut server)` makes a pipe, posts one end as `\srv\<name>` (**15A**) and serves `base-proto` requests from the other through `base_proto::serve`, one at a time, until the pipe ends; every client arrives through the one pipe as `ClientId(0)`. `test-qemu` runs `udrv-test.exe` (`drv/usr/test`) this way on both architectures: started by sm with `hw = true`, it checks DMA memory written, synced and read back, `MtMapDevice` refusing RAM, and one register of a device it is given (the PL011's PeriphID through `match = { dt = "arm,pl011" }` on aarch64; the HPET, named in `cfg`, on amd64), and serves the results as `\srv\utest\status`, which `\cfg\mounts` mounts at `\utest` and the session types.

*`udrv-sd.exe` (`drv/usr/st/sd`):* the SD card in an SD host controller (the SD Host Controller Simplified Specification's registers, touched only 32 bits at a time), the Pi 4's EMMC2 through `match = { dt = "brcm,bcm2711-emmc2" }`, published as `\srv\sd0` like the other block servers (`data`, read-write, and `bsize`, `512`). Polled, by PIO through the buffer data port (no DMA); one SDSC, SDHC or SDXC card at 3.3 V, 4-bit, Default Speed (25 MHz), found when it starts: reset, `CMD0`, `CMD8`, `ACMD41` (1 s), `CMD2`, `CMD3`, `CMD9` for the size, `CMD7`, `ACMD6`, `CMD16` on SDSC. The base clock is the capabilities register's, or `cfg` `clock=<hz>`. Reads and writes of up to 64 KiB are `CMD17`/`CMD18` and `CMD24`/`CMD25` with Auto `CMD12`; an error resets the command and data lines. A second `sys-fat.sys` (`fat_sd`, `cfg = "blk=sd0;srv=fat1;part=auto"`) serves its volume, which `\cfg\mounts` puts at `D:\`.

*`sdk_udrv::usb`, `udrv-kbd.exe` and `udrv-mou.exe` (`drv/usr/hid/{kbd,mou}`):* HID class drivers over `\srv\usb0`, started with `mount = true` and no `hw`. `usb::find((class, subclass, protocol))` mounts `\srv\usb0` at `\usb`, takes the first device whose `desc` has that interface (alternate setting 0) with an interrupt IN endpoint and opens `ep<n>in`; `Iface::request` sends a class request with no data stage through its `ep0`. Both use the boot protocol (`SET_PROTOCOL` 0, then `SET_IDLE` 0, which may stall) and, after an interrupt read that times out, sleep 10 ms (`sdk_std::sleep`, a timed `MtWaitAddress`) so `sys-xhci.sys`, which serves one request at a time and holds it while it waits, gets to other clients. `udrv-kbd.exe` posts `kbd1`, which the kernel feeds into `\dev\cons`: 8-byte reports to UTF-8 (US layout like `sys-ps2kbd.sys`: Shift, Caps Lock, Ctrl+letter as control codes, Enter as CR; rollover reports dropped), a held key repeating after 500 ms every 33 ms; `data` reads block until there is text. `udrv-mou.exe` posts `mou0`, whose `data` blocks for the next report and returns `m <dx> <dy> <buttons> <msec>\n` (buttons as Plan 9 counts them: 1 left, 2 middle, 4 right). A read blocks each driver's one request loop. `test-qemu -a` adds `usb-kbd` and `usb-mouse` to its `qemu-xhci` and types `dir \Vol\` on the USB keyboard through QEMU's monitor.

*`sdk_udrv::ether`, `udrv-genet.exe` and `udrv-vnet.exe` (`drv/usr/net/{genet,vnet}`):* NIC drivers implement `ether::Nic` (`mac`, `recv` giving one frame or `MTOS_ERR_TIMEOUT` within a few ms, `send`), and `ether::serve(name, nic)` posts `\srv\<name>` with `data` and `addr`, which the kernel attaches to `\net\`. Both are polled, `hw = true`, post `ether0`, and the address comes from `\cfg\net`. `udrv-genet.exe` drives the Pi 4's GENET v5 (`match = { dt = "brcm,bcm2711-genet-v5" }`, `mac=` from the DT, `cfg` `phy=1`): UniMAC reset, MAC address, RGMII with the PHY's receive delay, DMA ring 16 alone (256 receive buffers of 2 KiB, the 2-byte alignment pad skipped; one transmit buffer, each send waited for), and over MDIO autonegotiation, then a link checked every 500 ms while down, its speed from the 1000BASE-T and advertisement registers; frames sent while it is down are dropped. It has not run yet: QEMU has no GENET. `udrv-vnet.exe` drives a virtio 1.x network device on virtio-mmio version 2 (`match = { dt = "virtio,mmio" }`, which nothing on the Pi matches; a window holding no network device is refused): `VIRTIO_NET_F_MAC` and `VIRTIO_F_VERSION_1` only, a receive queue of 16 buffers kept full and a transmit queue used one frame at a time, each behind the 12-byte header. `test-qemu -a` gives QEMU `virt` a `virtio-net-device` on user networking (modern virtio-mmio, on the window the DT lists first), and the session runs `a.exe | dial.exe tcp!10.0.2.2!<port>` against a listener `xtask` opens on the host, which answers `net: ` and what it read in upper case. `test-qemu` (amd64) gives it QEMU's `sdhci-pci` at the address OVMF assigns, named in `cfg` as no device tree finds it, holding a 4 GiB SDHC copy of the disk, and the session lists and reads `D:\` and finds `D` in `\vol\`.

### 11.2 `cmd.exe` & M1 Utilities (`usr/cmd`)

* Built with `#![no_std]` + `sdk-std` linking `mtos.dll` only (**8A**).
* Required M1 commands: `dir` (directory listing on `C:\` and `\proc\`/`\vol\`/`\srv\`), `type` (read file to stdout), `cd` (updates `cwd` / per-drive dir via `MtSetCwd`/`MtGetCwd`), `echo`, `exit`, and pipeline operator `a.exe | b.exe` implemented via `MtPipe` + `MtCreateProcess` + `MtWaitProcess`.
* Interactive input reads `\dev\cons`, receiving seamlessly from `COM1` serial RX and every keyboard, `sys-ps2kbd.sys` (`\srv\kbd0`) and `udrv-kbd.exe` (`\srv\kbd1`), per **22B**.
