# MT-DOS General Design, Architecture & Philosophy

| Field | Value |
| :--- | :--- |
| **System Name** | MT-DOS (*DOS for Modern Times*) |
| **Kernel Binary** | `doskrnl.exe` (built from `doskrnl/ex`, crate `doskrnl-ex`) |
| **Runtime Binary** | `dos.dll` (built from `dosdll/dll`, crate `dosdll-dll`) |
| **Document Version** | 2.1 (Reconciled with Decisions `1A`–`12A` and `13A`–`33A` / `22B`) |
| **Primary Audience** | Human maintainers and AI coding agents implementing MT-DOS |
| **Target Architectures** | Architecture-independent 64-bit little-endian (`amd64` primary bring-up; `aarch64` CI compile-checked) |
| **Language & Safety** | Rust `#![no_std]` core, safe-first (`#![forbid(unsafe_code)]` default), strict acyclic Cargo DAG |
| **Binary Format** | ELF64 (`ELFCLASS64`, `ELFDATA2LSB`, `ET_DYN`) with `.exe`, `.dll`, and `.sys` extensions |
| **Naming Prefix** | Workspace crates: path-derived (`doskrnl/ke/vm` -> `doskrnl-ke-vm`) · Ring 0 drv: `sys-*` · Ring 3 drv: `udrv-*` · Utils: `util-*` · Syscalls: `Dos<Action>` · Error: `DosStatus` |

**Companion Documents:**
* **Runtime library (`dos.dll`), loader & C ABI:** `dosdll-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `doskrnl-design.md`
* **Ordered slices, verification gates, M1 DoD & post-M1 phases:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Design Philosophy & Core Principles

MT-DOS (*DOS for Modern Times*) blends three distinct ideas into a minimal, single-user, safe-Rust-first 64-bit operating system:

1. **Plan 9-Style Uniform Namespace with Classic DOS Ergonomics:**
   Every OS resource—processes, environment variables, pipes, devices, networking, and published IPC services—lives as files under the virtual system root `\`. Classic disk volumes remain clean drive-letter roots (`A:`–`Z:`) stored as sibling namespace keys rather than nested symlinks or Unix-style root mounts. Backslash (`\`) is the sole canonical separator.
2. **Safe-Rust-First & Minimal Trusted Computing Base:**
   All core logic defaults to `#![no_std]` and `#![forbid(unsafe_code)]`. Where hardware interaction, atomic rings, loaders, or C ABIs demand `unsafe`, it is isolated behind typed contracts, minimal audited modules, and three-tier safety documentation. Core crates maintain zero external `crates.io` dependencies (with one strictly isolated, audited exception for Milestone 1–4 networking: `smoltcp`, Option Y).
3. **Strict Acyclic Layering & Clean Contracts:**
   Every subsystem connects through a strict directed acyclic graph (DAG) with cycle-breaking trait hooks wired exclusively at the composition root (`doskrnl/ex`). Out-of-tree drivers (Ring 0 `*.sys` and Ring 3 `udrv-*.exe`) compile independently against stable ABI/protocol contracts (`base-kabi`, `base-proto`) and never reach into kernel internals.
4. **Unified Binary & Runtime Model:**
   All executables, shared libraries, kernel images, and kernel drivers share one strict, stripped-safe little-endian ELF64 `ET_DYN` container validated solely through program headers (`phdr`) and distinct `PT_NOTE` kind tags (`MT_KIND_KRNL`, `MT_KIND_EXE`, `MT_KIND_DLL`, `MT_KIND_SYS`) with mandatory $\text{W} \oplus \text{X}$ enforcement. In user space, `dos.dll` is the single runtime library required by native programs—eliminating the multi-DLL web of legacy platforms.
5. **Single Protocol for Everything:**
   A lightweight 7-byte little-endian 9P2000-inspired wire codec (`base-proto`) unifies Ring 0 built-in servers, loadable `*.sys` drivers, and Ring 3 `udrv-*.exe` driver servers behind a single `Server` trait with explicit caller context (`ReqCtx`). High-throughput bulk data bypasses message framing via lock-free shared-memory `base-ring` sections.
6. **Clean Ring 0 / Ring 3 Separation:**
   The kernel never parses configuration files (TOML belongs exclusively in Ring 3 `sm.exe`), never performs path lookups during binary or driver loading (callers pass open `DosFid` handles), never exposes BSD sockets (networking is entirely file-based under `\net\`), and enforces a minimal drop-only capability bitmask (`cap_mask`) on spawned processes to prevent `DOS_NS_CLEAN` sandboxes from escalating into Ring 0.

---

## 2. Agent Operating Rules & Hard Constraints

Before creating files, adding dependencies, or editing code anywhere in MT-DOS, follow these mandatory rules verbatim:

### 2.1 Mandatory Rules (MUST / MUST NOT)

1. **MUST** keep every workspace crate dependency edge strictly matching Section 5.2 (DAG). **MUST NOT** introduce cyclic imports or upward imports.
2. **MUST** use `#![no_std]` in `base/*`, `doskrnl/*`, `boot/*`, `dosdll/*`, `drv/sys/*`, and Milestone 1 user binaries (`sm.exe`, `cmd.exe`). Heap allocation uses `extern crate alloc` only after the crate's allocator is initialized.
3. **MUST** place `#![forbid(unsafe_code)]` at the crate root of every crate not explicitly authorized to use `unsafe` in Section 6.3.
4. **MUST** isolate any required `unsafe` block to the smallest possible module, enable `#![deny(unsafe_op_in_unsafe_fn)]`, `#![deny(clippy::undocumented_unsafe_blocks)]`, and `#![deny(clippy::missing_safety_doc)]`, add a `// SAFETY:` comment above every `unsafe` block/impl, add `# Safety` docs to every `unsafe fn`, and maintain a crate-level `SAFETY.md`.
5. **MUST NOT** add any third-party crate to `base/` or `doskrnl/`, with **one sole audited exception (Option Y)**: `smoltcp` (with `default-features = false`, `#![no_std]`) strictly inside `doskrnl/sv/net` (`doskrnl-sv-net`). Because `#![forbid(unsafe_code)]` does not constrain dependencies, `xtask check-safety` MUST explicitly audit the `unsafe` footprint of `smoltcp` and its allowlisted transitive crates.
6. **MUST NOT** place architecture-specific registers, instructions, port I/O, page-table constants, interrupt-controller logic, ACPI/DT parsing, or hardcoded physical addresses outside `doskrnl/hal/*` (and syscall trap stubs in `dosdll/sys`, or minimal boot transition code in `boot/efi/src/arch/*`).
7. **MUST** use **backslash (`\`)** as the canonical path separator in `doskrnl-ns` (`SEP = '\\'`). **MUST** reject any path containing `/` with `DOS_ERR_INVALID_ARG`. **MUST NOT** implement POSIX `/` root paths or NT UNC `\\server\share` syntax.
8. **MUST** keep filesystem and device servers completely unaware of drive letters (`A:`–`Z:`) and path separators. `doskrnl-ns` parses paths and transmits pre-split segment slices in `Twalk`.
9. **MUST** pass open `DosFid` handles (never path strings) into kernel calls that load binaries (`DosCreateProcess`, `DosLoadDriver`) to prevent Ring 0 path lookups and TOCTOU races. `exe_fid` MUST be opened read-only and is borrowed (caller clunks it).
10. **MUST** keep `dos.dll` as the **only** runtime `.dll` required for regular `main()` programs and standard libraries (`sdk-std`, C runtimes, future Rust `std` PAL).
11. **MUST** enforce strict $\text{W} \oplus \text{X}$ (`RX` / `R` / `RW`, never `RWX`) on every loaded ELF64 binary (`doskrnl.exe`, `*.exe`, `*.dll`, `*.sys`).
12. **MUST** use checked arithmetic (`checked_add`, `checked_mul`, `checked_sub`) when parsing ELF64 headers, FDT blobs, `base-proto` frames, partition tables, filesystem structures, or user-supplied buffer sizes.
13. **MUST** name every workspace crate after its path, with `/` replaced by `-` (`base/abi` -> `base-abi`, `doskrnl/ke/vm` -> `doskrnl-ke-vm`); out-of-tree driver crates keep their artifact names. **MUST** prefix Ring 0 drivers with `sys-` (`sys-*.sys`), Ring 3 drivers with `udrv-` (`udrv-*.exe`), syscalls with `Dos<Action>`, and errors with `DosStatus`. **MUST NOT** use `nt-` prefixes, `Nt*` syscall names, or `ntdll.dll`.
14. **MUST** keep `drv/` excluded from the kernel Cargo workspace so `sys-*.sys` and `udrv-*.exe` drivers compile independently against stable `base-kabi` / `base-proto` contracts.
15. **MUST** run `xtask` verification gates (see `mt_dos_roadmap.md`) before claiming a milestone or subsystem complete.
16. **MUST** start every source file (`*.rs`, `*.ld`, and any future C/asm sources) with the MPL 2.0 notice: `This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.` (as a `//` or `/* */` comment).

### 2.2 Explicitly Out-of-Scope Concepts for Milestone 1

Do **not** introduce the following during Milestone 1 unless explicitly instructed (see `mt_dos_roadmap.md` for deferred scheduling):

* Multi-user accounts, passwords, SIDs, ACLs, tokens, `winlogon`, `lsass`.
* Windows Registry, hives, `.LOG` files, COM/RPC, Win32/POSIX/OS/2 subsystems.
* SHA-256 manifest pinning or Ed25519 signature verification for `.sys` drivers (**9C**).
* Unified kernel/FS page cache implementation (only define the `BackingPager` trait hook per **4A**; M1 uses eager `Tread` COW sections per **13A**).
* SMP Application Processor (AP) bring-up or IPI shootdowns (only keep per-CPU struct layout, `Irql` tokens, and global lock-rank assertions SMP-ready per **5A**).
* Upstream Rust `library/std` PAL (`pal::mtdos`) (use `#![no_std]` + `sdk-std` for M1 per **8A**).
* Graphics/GUI stack (`\dev\draw`, `\dev\mouse`, `wm.exe`, `sdk-draw`).
* USB HID / mouse drivers (only COM1 serial RX + `amd64` `sys-ps2kbd.sys` are in M1 per **22B**).
* Live NIC drivers, live IPv4 TCP/UDP traffic, IPv6, DHCP, or DNS inside `doskrnl-sv-net` (M1 keeps `\net\` loopback/stub only per **24A**).
* Dynamic TLS (`DTV`, `__tls_get_addr`, `R_AARCH64_TLSDESC`) for runtime-loaded `*.dll`s (**27A**).
* Cross-process shared-section futex keying (`DOS_WAIT_SHARED`, **18A**).
* Real Raspberry Pi hardware drivers (keep `doskrnl-hal-fw-dt` / `doskrnl-hal-plat-rpi` traits clean and `aarch64` QEMU `virt` compile-checked only per **11A**).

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
| **6A** | Async multiplexing | Tagged `doskrnl-msg` + completion ring | Concurrent requests with `tag: u16`, `DosFlush(old_tag)` cancellation, and `DosWaitMany` returning 32-byte `DosCompletion`s. |
| **7A / Opt Y** | `doskrnl-sv-net` stack | `smoltcp` behind `NetEngine` trait | Sole audited third-party crate in `doskrnl/sv/net` (`default-features = false`, `#![no_std]`). |
| **8A** | `dos.dll` & Rust `std` | `sdk-std` first, `std` PAL later | M1 programs use `#![no_std]` + `sdk-std` linking `dos.dll` only. Defer `pal::mtdos` until ABI stabilizes. |
| **9C** | `.sys` verification | Minimal MVP check | Validate ELF64 header, `e_machine`, `PT_NOTE` (`MT_KIND_SYS`), and `KDRV_ABI_VERSION`. No crypto checks in M1. |
| **10B** | Third-party deps | Zero external crates in core | Zero `crates.io` deps in `base/` and `doskrnl/` except Option Y (`smoltcp` + allowlist in `xtask/`). |
| **11A** | Bring-up targets | `amd64` QEMU/OVMF + `sys-fat` | Primary test loop on `amd64` QEMU/OVMF; `aarch64` QEMU `virt` MUST compile-check in CI on every change. |
| **12A** | Milestone 1 DoD | Boot to `cmd.exe` + pipe | `bootx64.efi` -> `doskrnl.exe` -> core `\*\` + `C:\` (`sys-fat.sys`) -> `sm.exe` -> `cmd.exe` (`dir`, `type`, `cd`, `a.exe \| b.exe`). |

### 3.2 Reconciled Design & Implementation Decisions (`13A`–`33A` / `22B`)

| ID | Topic | Locked Choice | Implementation Consequence |
| :--- | :--- | :--- | :--- |
| **13A** | Multi-segment mapping & M1 sections | `DosReserveRange` + `desired_addr` + `len` on `DosUnmapView`; eager `Tread` COW in M1 | Keeps ELF policy in `dosdll-ldr`; unblocks M1 file-backed sections before Phase 2 `BackingPager`. |
| **14A** | Missing v1 `dos.h` syscalls | Full set in `DOS_API_VERSION = 1` | Adds `DosWaitProcess`, `DosWaitThread`, `DosCloseHandle`, `DosSetCwd`/`DosGetCwd`, `DosWstat`, `DosMapRing`, `DosSetThreadPointer`, `DosPostSrv`. |
| **15A** | Ring 3 server publishing | Plan 9 pipe-post into `\srv\<name>` | Server allocates `DosPipe`, posts server end via `DosPostSrv`, and speaks `base-proto` over the local end. |
| **16A** | `DOS_NS_CLEAN` sandbox boundary | Drop-only `cap_mask: u32` on `DosCreateProcess` | `DOS_CAP_LOAD_DRV`, `DOS_CAP_MOUNT`, `DOS_CAP_SPAWN`, `DOS_CAP_HW_ACCESS`; child gets `parent & cap_mask`. |
| **17A** | Completion ring & async buffers | Per-thread ring; slot reserved on submit; M1 bounce buffers | Returns `DOS_ERR_WOULD_BLOCK` when ring full; prevents use-after-unmap in Ring 0. |
| **18A** | Futex keying | 4-byte aligned `(AddressSpaceId, va)` in M1 | Spurious wakeups permitted; reserves `DOS_WAIT_SHARED` for `(section_id, offset)` later. |
| **19A** | `Namespace` split & `cwd` case | Split `MountTable` from `ProcessIoState` | Clones `root_fid`s on `DOS_NS_COPY`; preserves `cwd` case; rejects `/`; clones `dir_fid` before `Tcreate`. |
| **20A** | `Server` routing, `Tflush` & `Stat` | `ReqCtx { client, tag }`, `fid`/`tag` remapping, length-prefixed `Stat` | Fixes `\env\`/`\vol\` identity & concurrent `fid`s; `old_tag` settles before `Rflush`; leading `len: u16` on `Stat`. |
| **21A** | `HostApi` / `DriverVtable` v1 | Expanded stable v1 driver ABI | Adds client-channel IPC, PCI config R/W, `unmap_mmio`/`dealloc_dma`/DMA sync, time, sleep/yield, arch-gated port I/O, `on_flush`, IRQL rules. |
| **22B** | M1 interactive console input | **COM1 serial RX + Ring 0 `sys-ps2kbd.sys` in M1** | Typing works in both QEMU GUI display and headless `-nographic` serial; `sys-ps2kbd.sys` is `amd64`-only (`boot = false`). |
| **23B** | Boot disk & partition layout | Single GPT FAT32 partition (ESP + `C:\`) | Minimal MBR/GPT parser inside `sys-fat.sys` for M1/M2; unified disk image across QEMU and Pi 4. |
| **24A** | `doskrnl-sv-net` (`smoltcp`, Option Y) | Audit `smoltcp` `unsafe`; add `doskrnl-ke-vm` + `NetDeviceHook`; loopback/stub in M1 | IPv4 TCP/UDP in M2+; IPv6/DHCP/DNS deferred. |
| **25A** | Kernel `PT_NOTE` kind tag | Dedicated `MT_KIND_KRNL = 0x4D54_0004` | Hard boundary: `boot/` accepts `MT_KIND_KRNL` only; `DosCreateProcess` accepts `MT_KIND_EXE` only. |
| **26B** | `LdrUnload(dos.dll)` & cycles | `DOS_ERR_BUSY` on `dos.dll`; reject circular `DT_NEEDED` | Circular dependency graph returns `DOS_ERR_BAD_FORMAT`. |
| **27A** | DLL search path & dynamic TLS | `\lib\` only; forbid `PT_TLS` in `LdrLoad` DLLs (M1) | Avoids exe-dir DLL hijacking; defers `DTV` / `__tls_get_addr` / `R_AARCH64_TLSDESC`. |
| **28A** | `DosExitProcess` & destructors | `dosdll-rt` wrapper runs `DT_FINI_ARRAY` before raw exit trap | `DosAbort` invokes raw exit trap directly, bypassing destructors. |
| **29A** | `dosdll-rt` heap | Segregated-freelist/slab arena over 64 KiB–1 MiB sections | Keeps `(ptr, size, align)` ABI for `sdk-std`; `sdk/crt` adds size headers for `free`. |
| **30B** | `BootInfo` / `MTDB` crate | New `base/bootabi` (`base-bootabi`) crate | Shared solely by `boot/` and `doskrnl/hal/*`; keeps UEFI structs out of `base-abi`. |
| **31A** | `aarch64` UART & VirtIO transport | `#![forbid(unsafe_code)]` `base-rtl::fdt`; PCI + MMIO VirtIO | Reused by `bootaa64.efi` and `doskrnl-hal-fw-dt`; no hardcoded board addresses. |
| **32A** | Ring 3 DMA without IOMMU | `DOS_CAP_HW_ACCESS` direct-DMA mode (M2) | Explicitly non-DMA-isolated without IOMMU; upgrades to IOMMU domains in M3. |
| **33A** | Naming, layout & doc alignment | `sys-*.sys` / `udrv-*.exe`, `C:\DOS\Programs\` for OS executables (`fsdir-design.md`), drop `base-ring -> base-abi` | `sm.exe` skips `boot = true` in `drivers.toml`; standardizes all 5 companion specs. |

---

## 4. Terminology & Disambiguation

Do **not** confuse MT-DOS concepts with classic Windows NT 5.0 (2000), Unix/POSIX, or unmodified Plan 9:

| Term | Exact Meaning in MT-DOS | What It Is NOT |
| :--- | :--- | :--- |
| **`doskrnl.exe`** | The ELF64 kernel binary built from `doskrnl/ex` (`MT_KIND_KRNL`). | Not a PE32+ file, not `ntoskrnl.exe`, not launchable via `DosCreateProcess`. |
| **`dos.dll`** | Sole Ring 3 runtime ELF64 shared library (`dos.h` + `Ldr*` + heap/CRT). | Not `ntdll.dll`, not paired with `kernel32.dll`/`msvcrt.dll`. |
| **`sm.exe`** | Session Manager & supervisor in `C:\DOS\Programs\sm.exe` (first Ring 3 process; parses `\cfg\*`, spawns non-boot drivers, mounts secondary volumes, launches `cmd.exe`). | Not `smss.exe` + `services.exe` + `winlogon.exe` split across 3 daemons. |
| **`cmd.exe`** | Native MT-DOS CLI shell in `C:\DOS\Programs\cmd.exe` (uses `DosPipe` + `DosWaitProcess`). | Not a Win32 console app hosted by `csrss.exe`. |
| **`DosFid` (`fid`)** | Per-process `u32` handle referencing `(ChannelId, server_fid, Qid, offset, mode)` in `ProcessIoState`. | Not a typed NT kernel object pointer (`FILE_OBJECT`, `KEY_BODY`, `EVENT`). |
| **`base-proto` Server** | Any Ring 0 crate, `sys-*.sys`, or Ring 3 `udrv-*.exe` implementing `Server` (or speaking `base-proto` over a posted pipe). | Not an NT WDM driver using IRPs and `IO_STACK_LOCATION`. |
| **`sys-*.sys`** | Dynamically loadable **Ring 0** ELF64 driver (`ET_DYN`, `MT_KIND_SYS`, `HostApi`/`DriverVtable`). | Not a PE32+ file importing `ntoskrnl.exe` symbols. |
| **`udrv-*.exe`** | Dynamically loadable **Ring 3** ELF64 driver server (e.g., `udrv-xhci.exe`). No `.udrv` extension is used. | Not a privileged kernel module. |
| **`\`** (System root) | Root of OS virtual namespaces (`\proc\`, `\env\`, `\srv\`, `\vol\`, `\pipe\`, `\net\`, `\dev\`, `\lib\`). | Not a POSIX root containing user files (`C:\` holds disk files). |
| **`A:`–`Z:`** | Drive-letter roots stored as sibling `RootPrefix::Drive(u8)` keys in `MountTable`. | Not symlinks under `\??\`. |
| **`base-ring`** | Shared-memory lock-free SPSC/MPSC ring buffer for zero-copy bulk I/O data planes. | Not an IRP or MDL chain. |

---

## 5. Repository Layout & Strict Acyclic Crate DAG

### 5.1 Canonical Directory Layout

```text
doskrnl/                        # Kernel workspace -> outputs doskrnl.exe
  ex/         (doskrnl-ex)        # Layer 4: composition root, Phase 0/1 boot
  drv/        (doskrnl-drv) # Layer 3: .sys ELF64 loader & 5-step quiesce
  sv/
    srv/      (doskrnl-sv-srv)     # Layer 3: \srv\ service channel directory
    proc/     (doskrnl-sv-proc)    # Layer 3: \proc\ process/thread inspection
    env/      (doskrnl-sv-env)     # Layer 3: \env\ environment variables
    vol/      (doskrnl-sv-vol)     # Layer 3: \vol\ mounted drive letter list
    dev/      (doskrnl-sv-dev)     # Layer 3: \dev\ base (null, zero, cons, kdrv/ctl)
    pipe/     (doskrnl-sv-pipe)    # Layer 3: \pipe\ full-duplex pipes
    net/      (doskrnl-sv-net)     # Layer 3: \net\ TCP/IP stack (Option Y: smoltcp)
  ps/         (doskrnl-ps)          # Layer 2: processes, threads, caps, ns inheritance
  ns/         (doskrnl-ns)          # Layer 2: MountTable, ProcessIoState, union dirs
  msg/        (doskrnl-msg)         # Layer 2: tagged T/R routing, fid/tag remap, Flush
  mm/         (doskrnl-mm)  # Layer 2: VADs, reserve/map, COW, BackingPager hook
  ke/
    vm/       (doskrnl-ke-vm)   # Layer 1a: PFN DB, page tables, kernel heap, DMA/MMIO
    ts/       (doskrnl-ke-ts)   # Layer 1b: scheduler, DPCs, futex wait queues
  hal/                          # Layer 0: CPU, Platform & Firmware abstraction
    core/     (doskrnl-hal-core)         # Traits & arch-neutral types only
    cpu/
      amd64/  (doskrnl-hal-cpu-amd64)
      aarch64/(doskrnl-hal-cpu-aarch64)
    fw/
      acpi/   (doskrnl-hal-fw-acpi)    # Includes MADT ISO parsing for IRQ overrides (22B)
      dt/     (doskrnl-hal-fw-dt)      # Consumes base_rtl::fdt (31A)
    plat/
      pc/     (doskrnl-hal-plat-pc)
      vm/     (doskrnl-hal-plat-vm)      # COM1 TX/RX early console (22B)
      rpi/    (doskrnl-hal-plat-rpi)

base/                           # Shared #![no_std] Layer 0 crates (zero external deps)
  abi/        (base-abi)         # DosStatus, syscall IDs, PT_NOTE tags, caps, flags
  bootabi/    (base-bootabi)    # BootInfo, BootMemoryRegion, MTDB bundle structs (30B)
  proto/      (base-proto)       # 7-byte LE wire codec, Qid, Stat, ReqCtx, Server trait
  rtl/        (base-rtl)         # phdr-only elf64 parser, fdt scanner (31A), lists
  ring/       (base-ring)        # isolated minimal-unsafe SPSC/MPSC rings (no deps)
  kabi/       (base-kabi)    # #[repr(C)] HostApi, DriverVtable, KDRV_ABI_VERSION

boot/                           # UEFI bootloaders -> bootx64.efi, bootaa64.efi
  efi/        (boot-efi)
  vid/        (boot-vid)

dosdll/                         # Sole runtime library -> dos.dll
  dll/        (dosdll-dll)         # Composition root exporting dos.h C ABI
  ldr/        (dosdll-ldr)     # ELF64 dynamic loader (DT_NEEDED, RELRO, TLS, LdrLoad)
  rt/         (dosdll-rt)      # Segregated-freelist heap, exit wrapper, init/fini, abort
  sys/        (dosdll-sys)     # Per-arch syscall trap stubs

sdk/                            # Compiled INTO apps/drivers (never into doskrnl.exe)
  std/        (sdk-std)         # Safe Rust wrapper over dos.dll (M1 runtime)
  crt/        (sdk-crt)         # Optional C runtime shim targeting dos.dll (M3)
  kdrv/       (sdk-kdrv)    # Safe wrapper over base-kabi + export_kdrv!
  udrv/       (sdk-udrv)    # Ring 3 driver server loop & BAR/IRQ/DMA helpers
  draw/       (sdk-draw)        # Deferred (M3): client lib for \dev\draw, \dev\mouse

drv/                            # EXCLUDED out-of-tree workspace
  sys/                          # Ring 0 ELF64 sys-*.sys drivers
    fs/fat/   (sys-fat)         # M1: boot FAT32 + minimal MBR/GPT parser (23B)
    st/nvme/  (sys-nvme)
    st/ahci/  (sys-ahci)
    st/vblk/  (sys-virtio-blk)  # M1: VirtIO-PCI (amd64) & VirtIO-MMIO (aarch64) (31A)
    hid/ps2kbd/(sys-ps2kbd)     # M1 (amd64 only, boot=false): i8042 Set 1 -> \srv\kbd0 (22B)
    net/e1000/(sys-e1000e)      # Optional Ring 0 NIC
    net/vnet/ (sys-virtio-net)  # Optional Ring 0 NIC
    net/genet/(sys-bcmgenet)    # Optional Ring 0 RPi 4 NIC
    bus/pci/  (sys-pci)
    bus/dt/   (sys-dt)
  usr/                          # Ring 3 ELF64 udrv-*.exe driver servers (M2+)
    fs/{exfat,iso}/
    st/sd/
    net/{e1000,vnet,genet,usb}/
    av/{gpu,aud}/
    hid/{kbd,mou}/
    bus/xhci/

usr/                            # User-space system executables -> *.exe
  sm/         (sm.exe)          # M1 -> C:\DOS\Programs\sm.exe
  cmd/        (cmd.exe)         # M1 -> C:\DOS\Programs\cmd.exe
  wm/         (wm.exe)          # M3: Plan 9 rio-style window manager
  dns/        (dns.exe)         # M2+: \net\cs resolver
  tls/        (tls.exe)         # M2+: TLS proxy over \net\tcp\<id>\data
  util/{dir,type,copy,mount,bind,ps,ns,drvctl,fmt,chk}/ # -> C:\DOS\Programs\util-*.exe

cfg/                            # Default configs: drivers.toml, net.toml, mounts, hosts
tgt/                            # amd64-unknown-mtdos.json, aarch64-unknown-mtdos.json, {krnl,dll,exe,sys}.ld
xtask/                          # Host build/validation CLI (runs with host std)
```

### 5.2 Canonical On-Disk Directory Layout (`C:\`)

Specified in full by `fsdir-design.md`.

| Path | Contents |
| :--- | :--- |
| `C:\EFI\BOOT\` | UEFI bootloaders (`BOOTX64.EFI`, `BOOTAA64.EFI`) — shared GPT FAT32 partition (**23B**) |
| `C:\DOS\` | `doskrnl.exe` and `boot.bnd` (`MTDB` RAM boot bundle) |
| `C:\DOS\Programs\` | Core OS executables (`sm.exe`, `cmd.exe`, `util-*.exe`), bound to `\bin\` |
| `C:\DOS\Library\` | Shared runtime & libraries (`dos.dll`, base `*.dll`), bound to `\lib\` |
| `C:\DOS\Drivers\` | Loadable drivers (`sys-*.sys`, `udrv-*.exe`), bound to `\drv\` |
| `C:\DOS\Config\` | Default Ring 3 configuration (`drivers.toml`, `mounts`, `net.toml`, `hosts`), bound to `\cfg\` |
| `C:\Programs\` | Third-party applications, one folder each |
| `C:\ProgramData\` | `Config\`, `Drivers\`, `Library\`: local overrides bound before the `C:\DOS\` defaults |
| `C:\Home\` | Single-user personal files (`Documents\`, `Music\`) |

### 5.3 System-Wide Acyclic Crate Dependency Matrix

**Rule:** A crate MAY ONLY depend on crates listed in its `Allowed Internal Dependencies` column. **No cross-dependencies** between `doskrnl-sv-*` crates or sibling crates unless explicitly listed.

| Layer | Crate | Path | Allowed Internal Dependencies | `unsafe` Policy |
| :--- | :--- | :--- | :--- | :--- |
| **0a** | `base-abi` | `base/abi` | *(none)* | `#![forbid(unsafe_code)]` |
| **0a** | `base-bootabi` | `base/bootabi` | *(none)* | `#![forbid(unsafe_code)]` |
| **0a** | `base-ring` | `base/ring` | *(none)* (**33A**) | Minimal audited (`SAFETY.md`) |
| **0b** | `base-proto` | `base/proto` | `base-abi` | `#![forbid(unsafe_code)]` |
| **0b** | `base-rtl` | `base/rtl` | `base-abi` | `#![forbid(unsafe_code)]` |
| **0b** | `base-kabi` | `base/kabi` | `base-abi` | Minimal audited (raw C ptr types) |
| **0c** | `doskrnl-hal-core` | `doskrnl/hal/core` | `base-abi`, `base-bootabi` | Minimal audited (`unsafe fn` traits) |
| **0d** | `doskrnl-hal-cpu-{amd64,aarch64}` | `doskrnl/hal/cpu/*` | `doskrnl-hal-core`, `base-bootabi`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **0d** | `doskrnl-hal-fw-{acpi,dt}` | `doskrnl/hal/fw/*` | `doskrnl-hal-core`, `base-bootabi`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **0d** | `doskrnl-hal-plat-{pc,vm,rpi}` | `doskrnl/hal/plat/*` | `doskrnl-hal-core`, `base-bootabi`, `base-abi`, matching `fw/*` | Minimal audited (`SAFETY.md`) |
| **1a** | `doskrnl-ke-vm` | `doskrnl/ke/vm` | `doskrnl-hal-core`, `base-bootabi`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **1b** | `doskrnl-ke-ts` | `doskrnl/ke/ts` | `doskrnl-ke-vm`, `doskrnl-hal-core`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **2a** | `doskrnl-mm` | `doskrnl/mm` | `doskrnl-ke-vm`, `doskrnl-ke-ts`, `doskrnl-hal-core`, `base-abi`, `base-rtl` | Minimal audited (`SAFETY.md`) |
| **2b** | `doskrnl-msg` | `doskrnl/msg` | `base-proto`, `base-ring`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **2c** | `doskrnl-ns` | `doskrnl/ns` | `doskrnl-msg`, `base-proto`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **2d** | `doskrnl-ps` | `doskrnl/ps` | `doskrnl-ns`, `doskrnl-msg`, `doskrnl-mm`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `doskrnl-hal-core`, `base-proto`, `base-abi`, `base-rtl` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-drv` | `doskrnl/drv` | `base-kabi`, `doskrnl-mm`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `doskrnl-hal-core`, `doskrnl-msg`, `base-proto`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **3** | `doskrnl-sv-srv` | `doskrnl/sv/srv` | `doskrnl-msg`, `base-proto`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-proc` | `doskrnl/sv/proc` | `doskrnl-ps`, `doskrnl-msg`, `base-proto`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-env` | `doskrnl/sv/env` | `doskrnl-msg`, `base-proto`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-vol` | `doskrnl/sv/vol` | `doskrnl-ns`, `doskrnl-msg`, `base-proto`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-dev` | `doskrnl/sv/dev` | `doskrnl-msg`, `base-proto`, `doskrnl-ke-ts`, `doskrnl-hal-core`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-pipe` | `doskrnl/sv/pipe` | `doskrnl-msg`, `base-proto`, `base-ring`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `base-abi` | `#![forbid(unsafe_code)]` |
| **3** | `doskrnl-sv-net` | `doskrnl/sv/net` | `doskrnl-msg`, `base-proto`, `base-ring`, `doskrnl-ke-vm`, `doskrnl-ke-ts`, `base-abi` (+ **`smoltcp`** Option Y) | `#![forbid(unsafe_code)]` *(deps audited)* |
| **4** | `doskrnl-ex` | `doskrnl/ex` | All `doskrnl/*` + `base/*` | Minimal audited (entry/init only) |
| **Boot** | `boot-vid` | `boot/vid` | `base-bootabi` | Minimal audited (`SAFETY.md`) |
| **Boot** | `boot-efi` | `boot/efi` | `boot-vid`, `base-bootabi`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `dosdll-sys` | `dosdll/sys` | `base-abi` | Minimal audited (asm trap stubs) |
| **DLL** | `dosdll-rt` | `dosdll/rt` | `dosdll-sys`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `dosdll-ldr` | `dosdll/ldr` | `dosdll-sys`, `dosdll-rt`, `base-rtl`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **DLL** | `dosdll-dll` | `dosdll/dll` | `dosdll-ldr`, `dosdll-rt`, `dosdll-sys`, `base-abi` | Minimal audited (C exports) |
| **SDK** | `sdk-std` | `sdk/std` | `base-abi` (links `dos.dll` at runtime) | Minimal audited (FFI shim only) |
| **SDK** | `sdk-kdrv` | `sdk/kdrv` | `base-kabi`, `base-proto`, `base-abi` | Minimal audited (FFI shim only) |
| **SDK** | `sdk-udrv` | `sdk/udrv` | `sdk-std`, `base-proto`, `base-ring`, `base-abi` | Minimal audited (MMIO/DMA shim) |
| **Out** | `sys-*` (`drv/sys/*`) | Excluded workspace | `sdk-kdrv`, `base-kabi`, `base-proto`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **Out** | `udrv-*` (`drv/usr/*`) | Excluded workspace | `sdk-udrv`, `sdk-std`, `base-proto`, `base-ring`, `base-abi` | Minimal audited (`SAFETY.md`) |
| **User** | `sm.exe`, `cmd.exe`, `util-*` | `usr/*` | `sdk-std`, `base-abi` (+ `base-proto` if needed) | `#![forbid(unsafe_code)]` |

*For kernel-internal cycle-breaking trait hooks wired in `doskrnl/ex`, see `doskrnl-design.md`.*

---

## 6. Safe-Rust-First Policy & `unsafe` Governance

### 6.1 Required Crate-Level Lints

* **Default crates** (`#![forbid(unsafe_code)]`):
  ```rust
  #![no_std]
  #![forbid(unsafe_code)]
  ```
* **Authorized `unsafe` crates** (`base-ring`, `doskrnl-hal-core*`, `doskrnl-ke-ts`, `doskrnl-ke-vm`, `doskrnl-mm`, `doskrnl-drv`, `doskrnl-ex`, `boot/*`, `dosdll/*`, `sdk/*`, `drv/*`):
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
| `base/{abi,bootabi,proto,rtl}`, `doskrnl/{msg,ns,ps}`, `doskrnl/sv/*` (incl. `pipe`, `net`), `usr/*` | **NO** (`forbid`) | Safe bounds-checked Rust only. Third-party `smoltcp` + transitives (Option Y) audited explicitly via `cargo xtask check-safety` (**24A**). |
| `base/ring` (`base-ring`) | Yes (isolated) | Atomic `Acquire`/`Release` ordering, single-snapshot head/tail index reads before masking, power-of-two size checks, `SAFETY.md`. |
| `doskrnl/hal/*` | Yes (isolated) | Typed `PhysAddr`/`VirtAddr`, `Irql` LIFO restore, nested `with_user_access` (SMAP/PAN + lower-half VA bounds + fault-fixup table), `SAFETY.md`. |
| `doskrnl/ke/{ts,vm}`, `doskrnl/mm` | Yes (isolated) | Non-blocking kernel heap, global lock-rank assertions (**5A**), PFN refcounts, bounce buffers for async I/O (**17A**), `SAFETY.md`. |
| `doskrnl/drv`, `base/kabi`, `sdk/kdrv` | Yes (isolated) | `#[repr(C)]` boundary, `DriverId` resource tracker, scoped port I/O allowlist (**22B**), 5-step quiesce before unmap, `SAFETY.md`. |
| `doskrnl/ex` | Entry/boot only | Static Phase 0/1 wiring; delegate all logic to safe submodules. |
| `dosdll/{sys,rt,ldr,dll}`, `sdk/{std,udrv}` | FFI/asm/loader only | Validated ELF64 phdrs, $\text{W} \oplus \text{X}$ protection, `DosBuf`/`DosMutBuf` checked slice reconstruction, `SAFETY.md`. |
| `drv/sys/*`, `drv/usr/*` | MMIO/DMA/IRQ only | Scoped `HostApi` (`sys-*.sys`) or `DOS_CAP_HW_ACCESS`-gated BAR/DMA mappings (`udrv-*.exe`, **32A**), `SAFETY.md`. |

---

## 7. Binary Container & Linking Contract (ELF64)

### 7.1 Unified Rules for All Extensions

All binaries are **little-endian ELF64 `ET_DYN`** (`EI_CLASS = ELFCLASS64 (2)`, `EI_DATA = ELFDATA2LSB (1)`, `e_type = ET_DYN (3)`). File extensions are semantic conventions only; loaders **MUST** trust `PT_NOTE`, never the extension.

| Property | `doskrnl.exe` (Kernel) | `*.exe` (Apps & Ring 3 Drv) | `*.dll` (Shared Libs, `dos.dll`) | `sys-*.sys` (Ring 0 Drv) |
| :--- | :--- | :--- | :--- | :--- |
| **Privilege** | Ring 0 / EL1 | Ring 3 / EL0 | Ring 3 / EL0 | Ring 0 / EL1 |
| **Loader** | `boot/efi` | `doskrnl-mm` + `dosdll-ldr` | `dosdll-ldr` (`Ldr*`) | `doskrnl-drv` |
| **Entry** | `e_entry` (rel to link base `0`) | `e_entry` (called by `LdrInitializeThunk`) | Optional `DT_INIT_ARRAY`/`DT_FINI_ARRAY` | `entry_offset` inside `PT_NOTE` (`mt_driver_entry`) |
| **`DT_NEEDED`** | **FORBIDDEN** (zero) | Allowed (e.g., `dos.dll`) | Allowed (`dos.dll` has **none**) | **FORBIDDEN** (zero) |
| **`DT_SONAME`** | None | None | Exact DOS name (`dos.dll`, **no `lib*.so`**) | None |
| **Relocations** | `DT_RELA`, **`RELATIVE` only** | `DT_RELA`: `RELATIVE`, `GLOB_DAT`, `JUMP_SLOT`, `64`, static TLS | Same as `*.exe` (no `PT_TLS` in `LdrLoad` DLLs in M1, **27A**) | `DT_RELA`, **`RELATIVE` only** |
| **`PT_TLS`** | **FORBIDDEN** | Allowed | Allowed in startup deps; **FORBIDDEN** in `LdrLoad` (M1) | **FORBIDDEN** |
| **`DT_INIT_ARRAY`** | **FORBIDDEN** | Allowed | Allowed | **FORBIDDEN** |
| **`PT_GNU_RELRO`** | N/A | Required (`-z now -z relro`) | Required (`-z now -z relro`) | N/A |
| **`PT_NOTE` kind** | **`MT_KIND_KRNL = 4`** (**25A**) | `MT_KIND_EXE = 1` | `MT_KIND_DLL = 2` | `MT_KIND_SYS = 3` |

`PT_INTERP` is unused (`doskrnl-mm` always maps the kernel-cached `dos.dll` section into every new process).

### 7.2 `PT_NOTE` Metadata Format (Vendor `"MT-DOS"`)

Emitted in a dedicated `.mtnote` / `.mtdrv` section mapped into a `PT_NOTE` segment. Standard ELF64 note header:
* `namesz: u32 = 7` (exact length of `"MT-DOS\0"`, including the NUL byte).
* `descsz: u32` (byte length of `desc`, unpadded).
* `n_type: u32`.
* `name: [u8; 8] = *b"MT-DOS\0\0"` (7 bytes padded to 4-byte alignment).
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
10. At least one valid `"MT-DOS\0"` (`namesz == 7`) `PT_NOTE` matching the caller's exact expected `MT_KIND_*` exists.

### 7.4 Target & Linker Flags (`tgt/`)

* **Common:** `"relocation-model": "pic"`, `-z separate-code`, `-z max-page-size=4096`, `-z noexecstack`.
* **User mode (`*.exe`, `*.dll`):** `-z now`, `-z relro`, `PT_TLS` supported (except `LdrLoad` DLLs in M1, **27A**).
* **Kernel & `sys-*.sys`:** `"disable-redzone": true` (mandatory on `amd64` Ring 0), `"panic-strategy": "abort"`, SIMD/FP disabled unless HAL saves/restores FP state explicitly. Assert zero undefined external symbols (`-z defs`), zero `DT_NEEDED`, no `PT_TLS`, and no `DT_INIT_ARRAY`. Out-of-tree `sys-*.sys` drivers statically provide `compiler_builtins` (`memcpy`/`memset`/`memmove`) and a `#[panic_handler]` (logging via `HostApi::log` without unwinding).

---

## 8. Protocol Specification: `base-proto` (`base/proto`)

### 8.1 Constants & Wire Framing (1A)

* **Byte order:** Little-endian everywhere.
* **Header (7 bytes):** `size: u32` (total bytes including the 7-byte header) | `msg_type: u8` | `tag: u16`.
* **Constants:** `PROTO_VERSION = "MTDOS-1.0"`, `HEADER_LEN = 7`, `DEFAULT_MSIZE = 65_536`, `MAX_MSIZE = 1_048_576` (1 MiB), `NO_TAG = 0xFFFF`, `NO_FID = 0xFFFF_FFFF`.
* **Negotiation & chunking:** `doskrnl-msg` automatically executes `Tversion`/`Rversion` on channel attach. Callers MUST chunk reads/writes exceeding the negotiated `iounit` (where `iounit == 0` means `msize - 23`).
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
  * Directory `Tread` MUST start at `offset == 0` or an exact `Stat` record boundary (otherwise return `DOS_ERR_INVALID_ARG`).
  * `Twstat` unset sentinels (leave field unchanged): `qid` ignored, `mode = u32::MAX`, `size = u64::MAX`, `mtime_ns = u64::MAX`, `name = ""`.
* **In-memory `Stat` (`base/proto`):** owns its name inline (`name: [u8; 255]` + `name_len`), so `STAT_NAME_MAX = 255` UTF-8 bytes; longer names are rejected. `Twalk` carries at most `MAXWELEM = 16` names, and `WalkResult` is `{ nwqid: u16, wqid: [Qid; 16] }`.
* **Bounds rule:** Decoder **MUST** reject any message with `size < HEADER_LEN`, `size > min(buf.len(), negotiated_msize)`, trailing unconsumed bytes, or overflowed length arithmetic.

### 8.2 Message Table

Even IDs are client-to-server `T`-requests; odd IDs are server-to-client `R`-replies. *(IDs `102`/`103` are intentionally omitted/reserved because MT-DOS has no multi-user `Tauth`/`Rauth`.)*

| `MsgType` | ID | Payload Format | Notes |
| :--- | :--- | :--- | :--- |
| `Tversion` / `Rversion` | 100 / 101 | `msize[4] version[str]` | MUST use `tag == NO_TAG`. Negotiates `min(client, server, MAX_MSIZE)`. |
| `Tattach` / `Rattach` | 104 / 105 | `fid[4] attach_args[bytes]` -> `qid[13]` | Binds root of server tree to `fid`. |
| `Rerror` | 107 | `status[4] (DosStatus) diag[str]` | Error reply for any `T`-request using the same `tag`. |
| `Tflush` / `Rflush` | 108 / 109 | `old_tag[2]` -> `()` | Requests abort of in-flight `old_tag`. **`old_tag` MUST settle (normal reply or `Rerror(DOS_ERR_CANCELLED)`) before `Rflush` is sent** (**20A**). |
| `Twalk` / `Rwalk` | 110 / 111 | `fid[4] new_fid[4] nwname[2] wname[str]*` -> `nwqid[2] wqid[13]*` | Pre-split by `doskrnl-ns` (zero `\`, `/`, `.`, `..`). `nwname == 0` clones `fid` into `new_fid`. If `nwname > 0 && nwqid == 0`, return `Rerror(DOS_ERR_NOT_FOUND)`. On partial walk (`0 < nwqid < nwname`), `new_fid` remains unbound. |
| `Topen` / `Ropen` | 112 / 113 | `fid[4] mode[1]` -> `qid[13] iounit[4]` | `mode`: `0=R, 1=W, 2=RW, 0x10=TRUNC, 0x20=APPEND`. `iounit == 0` means `msize - 23`. |
| `Tcreate` / `Rcreate` | 114 / 115 | `fid[4] name[str] mode[1] kind[1]` -> `qid[13] iounit[4]` | Creates child under dir `fid` and mutates `fid` to the new entry (9P2000). `doskrnl-ns` clones `dir_fid` first so `DosCreate` preserves caller's `dir_fid` (**19A**). Allowed `kind`: `QID_FILE`, `QID_DIR` (reject unsupported bits). |
| `Tread` / `Rread` | 116 / 117 | `fid[4] offset[8] count[4]` -> `data[bytes4]` | `data.len() == 0` signals EOF. Directory reads return packed length-prefixed `Stat` records. |
| `Twrite` / `Rwrite` | 118 / 119 | `fid[4] offset[8] data[bytes4]` -> `count[4]` | If `fid` was opened with `APPEND` (`0x20`), server ignores `offset` and appends atomically at EOF. Returns bytes written. |
| `Tclunk` / `Rclunk` | 120 / 121 | `fid[4]` -> `()` | Releases `fid` on server. Always valid once `fid` exists. |
| `Tremove` / `Rremove` | 122 / 123 | `fid[4]` -> `()` | Removes entry and **always clunks `fid` even on error**. |
| `Tstat` / `Rstat` | 124 / 125 | `fid[4]` -> `stat[Stat]` | Returns length-prefixed `Stat`. |
| `Twstat` / `Rwstat` | 126 / 127 | `fid[4] stat[Stat]` -> `()` | Updates mutable metadata (rename/truncate/mtime); unset fields use sentinels above. |
| `Tshutdown` / `Rshutdown` | 128 / 129 | `fid[4] how[1]` -> `()` | Half-close: `1 = Read`, `2 = Write`, `3 = Both`. Used by `\pipe\` and `\net\tcp\`. |
| `Tring` / `Rring` | 130 / 131 | `fid[4] tx_bytes[4] rx_bytes[4]` -> `section_id[8] flags[4]` | Requests shared `base-ring` section for high-throughput bulk I/O. Mapped via `DosMapRing` (**14A**). |

### 8.3 Unified `Server` Trait (`base/proto`, Decision 20A)

`doskrnl-msg` allocates channel-unique `server_fid: u32`s on behalf of each client (recording the owner) and maps async `(client, tag)` into channel-unique `server_tag: u16` (up to 65,534 concurrent in-flight requests per channel). Every method receives `ReqCtx { client, tag }` so servers such as `\env\` and `\vol\` know caller identity without out-of-band state:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReqCtx {
    pub client: ClientId,
    pub tag: u16,
}

pub trait Server {
    fn version(&mut self, ctx: ReqCtx, msize: u32, version: &str) -> Result<(u32, &str), DosStatus>;
    fn attach(&mut self, ctx: ReqCtx, fid: u32, attach_args: &[u8]) -> Result<Qid, DosStatus>;
    fn flush(&mut self, ctx: ReqCtx, old_tag: u16) -> Result<(), DosStatus>;
    fn walk(&mut self, ctx: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus>;
    fn open(&mut self, ctx: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), DosStatus>;
    fn create(&mut self, ctx: ReqCtx, fid: u32, name: &str, mode: u8, kind: u8) -> Result<(Qid, u32), DosStatus>;
    fn read(&mut self, ctx: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus>;
    fn write(&mut self, ctx: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, DosStatus>;
    fn stat(&mut self, ctx: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus>;
    fn wstat(&mut self, ctx: ReqCtx, fid: u32, stat: &Stat) -> Result<(), DosStatus>;
    fn remove(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), DosStatus>;
    fn clunk(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), DosStatus>;
    fn shutdown(&mut self, _ctx: ReqCtx, _fid: u32, _how: u8) -> Result<(), DosStatus> {
        Err(DOS_ERR_UNSUPPORTED)
    }
    fn attach_ring(&mut self, _ctx: ReqCtx, _fid: u32, _tx: u32, _rx: u32) -> Result<(u64, u32), DosStatus> {
        Err(DOS_ERR_UNSUPPORTED)
    }
}
```

---

## 9. Namespace Model (Conceptual Overview)

MT-DOS exposes a unified virtual hierarchy rooted at `\` alongside classic DOS drive-letter roots (`A:`–`Z:`):

* **Separator:** Canonical backslash (`\`). Forward slash `/` is rejected (`DOS_ERR_INVALID_ARG`); POSIX `/` roots and NT UNC paths (`\\server\share`) are forbidden.
* **Hybrid Case Rule (2A):** ASCII case-insensitive for `\` mount prefixes and `A:`–`Z:` drive roots; backing servers control case sensitivity below the mount point. `ProcessIoState::cwd` preserves original case (**19A**).
* **Shared vs Per-Process State (19A):** `MountTable` is refcounted and shareable (`DOS_NS_SHARE`), cloned (`DOS_NS_COPY`), or empty (`DOS_NS_CLEAN`); `FidTable`, `cwd`, and `drive_cwds` always belong to per-process `ProcessIoState`.
* **Snapshot Bind Semantics:** `DosBind` snapshots the resolved `(server, cloned_root_fid, root_qid)` at bind time rather than creating a dynamic symlink.
* **Union Directories:** Multiple servers mounted at one prefix support `Replace`, `Before`, `After`, and optional `DOS_BIND_CREATE` flag (`MCREATE` rule) selecting the target for `DosCreate`.

*For `MountTable` / `ProcessIoState` structs, the exact 5-step resolution algorithm, and the initial boot namespace table, see `doskrnl-design.md`.*

---

## 10. Runtime & C ABI Specification: `dos.dll` (`dosdll/`)

`dos.dll` is mapped copy-on-write from a cached kernel section into **every** Ring 3 process. It has **zero `DT_NEEDED` dependencies**.

### 10.1 Canonical C ABI (`dos.h`, `DOS_API_VERSION = 1`)

* **Canonical `DosStatus` codes (`base/abi`, `u32`):** `DOS_OK = 0`, `DOS_ERR_INVALID_ARG = 1`, `DOS_ERR_NOT_FOUND = 2`, `DOS_ERR_NOT_DIR = 3`, `DOS_ERR_IS_DIR = 4`, `DOS_ERR_ACCESS = 5`, `DOS_ERR_BUSY = 6`, `DOS_ERR_EXISTS = 7`, `DOS_ERR_NO_MEM = 8`, `DOS_ERR_IO = 9`, `DOS_ERR_BROKEN_PIPE = 10`, `DOS_ERR_TIMEOUT = 11`, `DOS_ERR_CANCELLED = 12`, `DOS_ERR_UNSUPPORTED = 13`, `DOS_ERR_BAD_FORMAT = 14`, `DOS_ERR_ABI_MISMATCH = 15`, `DOS_ERR_UNLOADING = 16`, `DOS_ERR_WOULD_BLOCK = 17`, `DOS_ERR_BUFFER_TOO_SMALL = 18`.
* **Syscall IDs (`base/abi`):** `DOS_SYS_*`, numbered from `1` in `dos.h` declaration order over the calls that trap (`DOS_SYS_BIND = 1` … `DOS_SYS_UNLOAD_DRIVER = 40`). `Ldr*`, `DosHeap*` and `DosGetStartupInfo` stay inside `dos.dll`; `DosAbort` uses `DOS_SYS_EXIT_PROCESS`. `0` is invalid.
* **Timeout convention:** `timeout_ns == 0` means non-blocking poll; `timeout_ns == UINT64_MAX` means wait indefinitely.
* **Capability flags (`cap_mask`, 16A):** `DOS_CAP_LOAD_DRV = 1u << 0`, `DOS_CAP_MOUNT = 1u << 1`, `DOS_CAP_SPAWN = 1u << 2`, `DOS_CAP_HW_ACCESS = 1u << 3`, `DOS_CAP_ALL = 0x0Fu`. Effective child caps = `parent.cap_mask & requested_cap_mask` (drop-only).
* **Namespace inheritance flags (`ns_flags`):** `DOS_NS_SHARE = 0`, `DOS_NS_COPY = 1`, `DOS_NS_CLEAN = 2`.
* **Bind mode flags:** `DOS_BIND_REPLACE = 0`, `DOS_BIND_BEFORE = 1`, `DOS_BIND_AFTER = 2`, OR-able with `DOS_BIND_CREATE = 0x10` (`MCREATE` union-dir create flag).
* **Pipe flags:** `DOS_PIPE_STREAM = 0`, `DOS_PIPE_MSG = 1`.
* **Driver flags:** `DosLoadDriver` needs `DOS_CAP_LOAD_DRV` and takes the driver's allowed I/O ports as little-endian `u16`s in `ports`; `DosUnloadDriver` needs it too and takes `DOS_UNLOAD_FORCE = 1` in `flags`.
* **Protection flags (`prot`):** `DOS_PROT_READ = 1`, `DOS_PROT_WRITE = 2`, `DOS_PROT_EXEC = 4`; `READ` required, `WRITE | EXEC` rejected.
* **Trap ABI (`amd64`):** `rax` = `DOS_SYS_*`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9` (a `DosStr`/`DosBuf` takes two), `DosStatus` in `rax`; a call needing more than six words passes one pointer to an argument struct (`DOS_SYS_CREATE`: `DosCreateArgs`).
* **Futex flags (18A):** `DOS_WAIT_PRIVATE = 0`, `DOS_WAIT_SHARED = 1` (reserved; returns `DOS_ERR_UNSUPPORTED` in M1).
* **Entry signature:** `typedef int32_t (*DosEntryFn)(const DosStartupInfo* info);`.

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

*Note:* `DosExitProcess` is a `dosdll-rt` wrapper running `DT_FINI_ARRAY` in reverse order before issuing the raw kernel exit trap (**28A**). `DosQueryTime` accepts `NULL` for either out-pointer. `DosStat` / `DosGetCwd` return `DOS_ERR_BUFFER_TOO_SMALL` and write the required byte length to `*out_len` when `out` is too small.

### 10.2 `LdrInitializeThunk` Startup Sequence (`dosdll/ldr`)

See `dosdll-design.md` §4.3 for full bootstrap invariants (no GOT/static-pointer accesses or `PT_TLS` inside `dosdll-*` before Step 2; pre-seed `dos.dll` in module registry before Step 3; `\lib\`-only search per **27A**).

---

## 11. User-Space Architecture (`usr/*`)

### 11.1 `sm.exe`, `\cfg\drivers.toml` & `\cfg\mounts` (3A / 22B / 33A)

`sm.exe` (`C:\DOS\Programs\sm.exe`, `#![no_std]` + `sdk-std`, `#![forbid(unsafe_code)]`) is the first Ring 3 process and sole configuration parser (TOML is parsed strictly in Ring 3):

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
path = "\\drv\\udrv-xhci.exe"
ring = "user"
match = { pci_class = "0C:03:30" }
resources = ["pci_bar0", "irq", "dma_window"]
srv = "usb0"
boot = false
```

`\cfg\mounts` uses simple line-based entries (`<drive_or_prefix> <srv_name> <mode> [attach_args]`, `#` comments, blank lines ignored), e.g.:
```text
# Mount secondary FAT32 volume on D:\
D:\ fat1 replace part=1
```

After kernel Phase 1 hands off to `C:\DOS\Programs\sm.exe`:
1. Binds `C:\DOS\Config\` and `C:\ProgramData\Config\` (`DOS_BIND_BEFORE | DOS_BIND_CREATE`) onto `\cfg\`, likewise `\drv\`, and `C:\DOS\Programs\` onto `\bin\`, then parses `\cfg\drivers.toml`, `\cfg\mounts`, and (when networking is enabled) `\cfg\net.toml`.
2. **Skips** `boot = true` entries (already loaded by Phase 1 from `boot.bnd`) and entries whose optional `arch` does not match the running architecture (**33A**).
3. Loads non-boot `sys-*.sys` drivers (such as `sys-ps2kbd.sys` on `amd64`, **22B**) by opening their read-only `DosFid` and calling `DosLoadDriver(sys_fid, cfg, ports, &mut id)` (`ports`: the little-endian `u16` I/O ports from the entry's `ports = [...]`, e.g. `0x60`/`0x64`). If `sys-ps2kbd.sys` returns `DOS_ERR_NOT_FOUND`/`DOS_ERR_UNSUPPORTED` on headless hardware, log and continue.
4. Spawns Ring 3 `udrv-*.exe` drivers (M2+) with `DOS_NS_CLEAN` namespaces and tight `cap_mask` (only `DOS_CAP_HW_ACCESS` when explicitly required, **16A** / **32A**).
5. Mounts secondary volumes (`D:\`, `E:\`) from `\cfg\mounts` and restarts crashed Ring 3 servers.
6. Launches `C:\DOS\Programs\cmd.exe` and waits via `DosWaitProcess`.

### 11.2 `cmd.exe` & M1 Utilities (`usr/cmd`)

* Built with `#![no_std]` + `sdk-std` linking `dos.dll` only (**8A**).
* Required M1 commands: `dir` (directory listing on `C:\` and `\proc\`/`\vol\`/`\srv\`), `type` (read file to stdout), `cd` (updates `cwd` / per-drive dir via `DosSetCwd`/`DosGetCwd`), `echo`, `exit`, and pipeline operator `a.exe | b.exe` implemented via `DosPipe` + `DosCreateProcess` + `DosWaitProcess`.
* Interactive input reads `\dev\cons`, receiving seamlessly from both `COM1` serial RX and `sys-ps2kbd.sys` (`\srv\kbd0`) per **22B**.
