# MtOS Bootloader Design & Requirements Specification

| Field | Value |
| :--- | :--- |
| **Bootloader Binaries** | `bootx64.efi` (`amd64` UEFI) · `bootaa64.efi` (`aarch64` UEFI) |
| **Source Crates** | `boot-efi` (`boot/efi`) · `boot-vid` (`boot/vid`) |
| **Shared ABI Crate** | `base-bootabi` (`base/bootabi`, Decision **30B**) |
| **Container Format** | UEFI PE32+ application (loads ELF64 `ET_DYN` `mtoskrnl.exe` with `MT_KIND_KRNL`, **25A**) |
| **Language & Safety** | Rust `#![no_std]`, minimal audited `unsafe` (`SAFETY.md`), checked arithmetic |
| **Primary Targets** | `amd64` QEMU/OVMF (**M1**) · Raspberry Pi 4 / 400 `aarch64` UEFI (**M2**) |
| **Document Version** | 1.1 (Reconciled with Decisions `13A`–`33A` / `22B`) |

**Companion Documents:**
* **Overall philosophy, constraints, DAG, ELF64 & `base-proto`:** `mtos-design.md`
* **Runtime library (`mtos.dll`), loader & C ABI:** `mtdll-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `mtoskrnl-design.md`
* **Ordered slices, verification gates & Milestones 1–3:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Purpose, Scope & Design Philosophy

The MtOS bootloader (`bootx64.efi` / `bootaa64.efi`) is a **thin, disposable UEFI stage** whose sole job is to transition the platform cleanly from UEFI firmware into `mtoskrnl.exe` (`mtoskrnl/ex`) with a validated kernel image (`MT_KIND_KRNL`), an immutable hand-off descriptor (`BootInfo` from `base-bootabi`), and an in-memory **boot bundle** (`boot.bnd`) containing the minimal drivers required to mount `C:\`.

Core design principles:

1. **Disposable Stage, Zero Policy:** Performs no scheduling, no driver orchestration, no TOML/config parsing (**3A**), and no filesystem driver loading of its own. All bootloader memory is reclaimable after Phase 0, and `boot.bnd` is freed after `C:\` mounts in Phase 1.
2. **PE32+ Loader -> ELF64 OS:** UEFI firmware requires PE32+ `.efi` executables, while MtOS uses strict little-endian ELF64 `ET_DYN` binaries (`mtoskrnl.exe`, `*.exe`, `*.dll`, `sys-*.sys`). This boundary is strictly isolated in `boot/`.
3. **Read-Only Firmware Media Access:** Reads `\MTOS\mtoskrnl.exe` and `\MTOS\boot.bnd` solely through UEFI `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL` on the single GPT FAT32 partition serving both ESP and `C:\` in M1/M2 (**23B**). Never links `sys-fat.sys` and never supports NTFS.
4. **Architecture-Symmetric Hand-Off:** Both `amd64` and `aarch64` populate the exact same `#[repr(C)]` `BootInfo` (`176` bytes, `base-bootabi`), establish strict $\text{W} \oplus \text{X}$ higher-half mappings for `mtoskrnl.exe`, map MMIO/framebuffer separately from Normal Write-Back RAM, and jump with interrupts masked and caches coherent.
5. **Fail Loudly and Safely:** Any error before `ExitBootServices` prints clear diagnostics to both early console (GOP framebuffer if present) and serial/UART, then halts cleanly.

### 1.1 Out of Scope for the Bootloader

* Parsing TOML or user configuration files (**3A** — strictly inside `sm.exe`).
* Carrying non-storage drivers such as `sys-ps2kbd.sys` in `boot.bnd` (`sys-ps2kbd.sys` is loaded from `\drv\` by `sm.exe` with `boot = false`, **22B**).
* Bringing up SMP Application Processors (APs) — executes on BSP only (**5A**).
* Legacy BIOS / MBR / CSM booting.
* NTFS support or custom primary filesystem readers (custom FS loads via `boot.bnd` in M3).
* Runtime cryptographic verification in M1 (**9C** — deferred to M3).

---

## 2. Hard Constraints, DAG & `unsafe` Governance

| Crate | Path | Allowed Internal Dependencies | External Deps | `unsafe` Policy |
| :--- | :--- | :--- | :--- | :--- |
| `base-bootabi` | `base/bootabi` | *(none)* | Zero | `#![forbid(unsafe_code)]` |
| `boot-vid` | `boot/vid` | `base-bootabi` | Zero | Minimal audited (`SAFETY.md`) |
| `boot-efi` | `boot/efi` | `boot-vid`, `base-bootabi`, `base-rtl`, `base-abi` | Zero | Minimal audited (`SAFETY.md`) |

1. **`#![no_std]` Mandatory** across `base/bootabi`, `boot/vid`, and `boot/efi`. Pre-`ExitBootServices` dynamic memory uses UEFI `AllocatePages` / `AllocatePool` safely.
2. **No Kernel Crate Imports:** `boot/` MUST NOT depend on `mtoskrnl/hal/*`, `mtoskrnl/ke/*`, `mtoskrnl/mm/*`, or any `mtoskrnl-sv-*` crate. Shared boot hand-off types live strictly in `base-bootabi` (**30B**). Early `aarch64` DTB scanning reuses `#![forbid(unsafe_code)]` `base_rtl::fdt` (**31A**).
3. **Strict `unsafe` Lints & Documentation:** Both `boot/vid` and `boot/efi` MUST enable:
   ```rust
   #![no_std]
   #![deny(unsafe_op_in_unsafe_fn)]
   #![deny(clippy::undocumented_unsafe_blocks)]
   #![deny(clippy::missing_safety_doc)]
   ```
   Every `unsafe` block/impl requires a `// SAFETY:` comment, every `unsafe fn` requires `# Safety` docs, and each crate maintains `SAFETY.md`.
4. **Checked Arithmetic Everywhere:** All UEFI buffers, memory map descriptors, ELF64 phdrs (`base_rtl::elf64`), FDT nodes (`base_rtl::fdt`), GOP pixel offsets, and `MTDB` entries use `checked_add`, `checked_mul`, and `checked_sub`.
5. **Strict $\text{W} \oplus \text{X}$:** `mtoskrnl.exe` segments are mapped `RX`, `R`, or `RW`—never `RWX`.

---

## 3. Repository Structure, Build Targets & Shared GPT FAT32 Layout

### 3.1 Directory Layout

```text
boot/
  vid/                         # Crate: boot-vid
    Cargo.toml
    SAFETY.md
    src/
      lib.rs                   # Framebuffer console, RAM shadow buffer / clear-and-wrap scroll
      font.rs                  # Embedded fixed-width monospace bitmap font (8x16)
      pixel.rs                 # Checked RGBX / BGRX / Bitmask blitting (with masks)
  efi/                         # Crate: boot-efi
    Cargo.toml
    SAFETY.md
    src/
      main.rs                  # efi_main entry point & linear boot pipeline
      uefi.rs                  # Minimal #[repr(C)] UEFI tables, GUIDs & protocols
      fs.rs                    # ESP file loading via EFI_SIMPLE_FILE_SYSTEM_PROTOCOL
      bundle.rs                # MTDB RAM boot bundle parser & validator
      loader.rs                # base_rtl::elf64 (MT_KIND_KRNL), segment mapping & RELATIVE relocs
      memmap.rs                # GetMemoryMap retry loop, UEFI type normalization
      handoff.rs               # BootInfo builder & final jump contract
      arch/
        amd64.rs               # 4-level paging, CR3, COM1 early serial, interrupt mask
        aarch64.rs             # EL2 -> EL1 drop, TCR/MAIR/TTBR, icache/TLB, base_rtl::fdt UART
```

### 3.2 Build Targets

| Binary | Rust Target | Milestone | Status |
| :--- | :--- | :--- | :--- |
| `bootx64.efi` | `x86_64-unknown-uefi` | Milestone 1 | Primary QEMU/OVMF bring-up & smoke test (**11A**) |
| `bootaa64.efi` | `aarch64-unknown-uefi` | M1 compile / M2 live | CI compile-check in M1 (**11A**); live Pi 4 / 400 in M2 |

### 3.3 Canonical Shared GPT FAT32 Partition Layout (**23B**)

A single GPT FAT32 partition serves as both the UEFI ESP and `C:\` in M1/M2 (giving QEMU and Raspberry Pi 4 one unified bootable image; splits into separate ESP + custom FS partitions in M3; `fsdir-design.md` is canonical):

```text
\EFI\
  BOOT\
    BOOTX64.EFI                # amd64 UEFI bootloader (bootx64.efi)
    BOOTAA64.EFI               # aarch64 UEFI bootloader (bootaa64.efi)
\MTOS\
  mtoskrnl.exe                  # ELF64 ET_DYN kernel binary (MT_KIND_KRNL, 25A)
  boot.bnd                     # Contiguous RAM boot bundle (MTDB v1: sys-virtio-blk.sys, sys-fat.sys)
  Programs\                    # sm.exe, cmd.exe, util-*.exe
  Library\                     # mtos.dll
  Drivers\                     # sys-*.sys (incl. amd64 sys-ps2kbd.sys, 22B), udrv-*.exe
  Config\                      # drivers.toml, mounts, net.toml
\Programs\                     # Third-party apps, one folder each
\ProgramData\                  # Config\, Drivers\, Library\ overrides
\Home\                         # Documents\, Music\
```

---

## 4. Functional Requirements & Boot Sequence

1. **Initialize UEFI Handle & Early Output:**
   * Validate non-null `EFI_HANDLE` and `EFI_SYSTEM_TABLE` signature/revision.
   * Disable UEFI watchdog timer (`SetWatchdogTimer(0, ...)`).
   * Bring up early serial (`COM1` on `amd64`; on `aarch64`, check `EFI_DTB_TABLE_GUID` via `base_rtl::fdt` (**31A**) to locate `early_uart_phys` / `early_uart_kind` without hardcoded addresses, falling back to UEFI serial protocol pre-exit if needed).
   * Locate `EFI_GRAPHICS_OUTPUT_PROTOCOL` (GOP), if present, and initialize `boot-vid` (including `red_mask`/`green_mask`/`blue_mask`/`reserved_mask` for `Bitmask` modes). Headless boot (no GOP) MUST succeed cleanly.
2. **Locate ESP & Load Files into RAM:**
   * Open `EFI_LOADED_IMAGE_PROTOCOL` -> `DeviceHandle` -> `EFI_SIMPLE_FILE_SYSTEM_PROTOCOL`.
   * Read `\MTOS\mtoskrnl.exe` into bounded, 4 KiB-aligned `AllocatePages` (`EfiLoaderData`) memory.
   * Read `\MTOS\boot.bnd` into contiguous, 4 KiB-aligned `AllocatePages` (`EfiLoaderData`) memory, recording its exact physical span so step 7 marks it `BootMemoryKind::BootBundle`.
3. **Validate & Map `mtoskrnl.exe` (ELF64 `ET_DYN`, `MT_KIND_KRNL`):**
   * Validate using `#![forbid(unsafe_code)]` `base_rtl::elf64` (phdr-only; ignores `shdr`) requiring:
     * All 10 validation checks from `mtos-design.md` §7.3 (magic, `ELFCLASS64`, `ELFDATA2LSB`, `EV_CURRENT`, `ET_DYN`, matching `e_machine`, checked bounds, non-overlapping `PT_LOAD`, `p_vaddr + p_memsz` overflow, congruence, strict $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, `DT_RELA` only, `e_entry` inside `RX`).
     * Valid `"MTOS\0"` (`namesz == 5`) `PT_NOTE` with **`n_type == MT_KIND_KRNL (0x4D54_0004)`** and `boot_abi_version == 1` (**25A**). Reject `MT_KIND_EXE`, `MT_KIND_DLL`, and `MT_KIND_SYS`.
     * Zero `DT_NEEDED`, no `PT_TLS`, no `DT_INIT_ARRAY`.
   * `e_entry` is relative to link base `0`; `kernel_virt_base` is a shared fixed constant per architecture in v1 (KASLR deferred).
   * Allocate physical frames covering the rounded-up virtual span (zeroing `.bss`), record span as `BootMemoryKind::KernelImage`, copy `PT_LOAD` segments, and apply **`RELATIVE` relocations only** (`R_X86_64_RELATIVE` / `R_AARCH64_RELATIVE`).
4. **Validate RAM Boot Bundle (`boot.bnd`):**
   * Validate `MTDB` magic, version (`1`), header size, checked `offset + size <= total_bytes`, 4 KiB payload alignment, non-overlapping spans, valid UTF-8 names (no `\`, `/`, `\0`), and **no duplicate entry names**.
   * In M1 (`amd64`), `boot.bnd` carries `sys-virtio-blk.sys` and `sys-fat.sys`. (`sys-ps2kbd.sys` is NOT placed in `boot.bnd`; `sm.exe` loads it from `\drv\` per **22B**.)
5. **Discover Firmware Tables & Emit Bring-Up Marker:**
   * Scan `ConfigurationTable` for `ACPI_20_TABLE_GUID` (preferred on `amd64`, fallback ACPI 1.0) and `EFI_DTB_TABLE_GUID` (primary on `aarch64`, scanned via `base_rtl::fdt` for `early_uart_*` per **31A**).
   * Record `runtime_services_phys` (optional).
   * Emit `"MTOS boot ok"` on serial right before exiting boot services during Slice 2 bring-up verification.
6. **Exit UEFI Boot Services (Canonical Retry Loop):**
   * Allocate a memory-map buffer sized `map_size + (8 * desc_size)` *before* the loop.
   * On every attempt (up to 3 tries, zero intervening prints or allocations): **reset `map_size = buf_capacity`**, call `GetMemoryMap`, capture `map_key`, and call `ExitBootServices(image_handle, map_key)`. Retry only on `EFI_INVALID_PARAMETER`.
   * Never invoke UEFI Boot Services or GOP protocol methods after `ExitBootServices` succeeds.
7. **Normalize Memory Map & Build Kernel Page Tables:**
   * Iterate UEFI descriptors using **`desc_size`** (never `size_of::<EfiMemoryDescriptor>()`).
   * Convert UEFI memory types explicitly (and sort/coalesce adjacent matching regions):
     * `EfiConventionalMemory` -> `Usable`
     * `EfiBootServicesCode`, `EfiBootServicesData`, `EfiLoaderCode` -> `BootReclaimable`
     * `EfiACPIReclaimMemory` -> `FirmwareData`
     * `EfiACPIMemoryNVS`, `EfiRuntimeServicesCode`, `EfiRuntimeServicesData` -> `FirmwareRuntime`
     * `EfiMemoryMappedIO`, `EfiMemoryMappedIOPortSpace`, `EfiUnusableMemory`, `EfiPalCode` -> `Reserved`
     * `EfiLoaderData` -> split explicitly to tag exact sub-ranges as `BootBundle`, `KernelImage` (kernel span **and the boot stack**, so Phase 0 cannot reclaim the stack it runs on), `PageTables`, and `FirmwareData` (`BootInfo` and, on `aarch64`, the loader's copy of the DTB) (`BootInfo`, normalized memmap, DTB copy if needed); remainder becomes `BootReclaimable`.
   * Build fresh higher-half page tables mapping:
     * `mtoskrnl.exe` `PT_LOAD` segments with strict $\text{W} \oplus \text{X}$ (`RX`, `R`, `RW`) and unmapped guard pages.
     * Higher-half direct map (`HHDM`) covering **RAM only** (Normal Write-Back cacheable).
     * **Dedicated MMIO virtual window** (separate from Normal Write-Back HHDM!) mapping GOP framebuffer (`WC`/`Normal-NC` or `Device-nGnRnE`) and early UART MMIO (`Device-nGnRnE`) to avoid mismatched-attribute aliasing and speculative MMIO faults on `aarch64`.
     * Temporary identity map of the trampoline jump page (removed by `mtoskrnl-ke-vm` in Phase 0).
     * Fresh kernel boot stack (**128 KiB** minimum; **256 KiB recommended in debug builds**) mapped `RW`, non-executable, with an unmapped guard page below.
8. **Transfer Control to `mtoskrnl.exe`:**
   * Execute arch quiesce sequence (Section 7) and jump to `kernel_virt_base + e_entry` passing `&BootInfo` (HHDM pointer).

---

## 5. Early Video & Console Subsystem (`boot/vid`, `boot-vid`)

* **Pixel Formats:** Supports `Rgbx8888`, `Bgrx8888`, and 32-bpp `Bitmask` (recording `red_mask`, `green_mask`, `blue_mask`, `reserved_mask` into `BootFramebuffer`). Rejects non-32-bpp modes and `PixelBltOnly` gracefully, falling back to serial.
* **Checked Blitting:** Computes every byte offset via `(y * stride_pixels + x) * 4` using checked arithmetic against `fb_size`.
* **Embedded Font & Scrolling:** Compact 8$\times$16 bitmap font compiled into `.rodata` (no heap): CP437 glyphs from VileR's "Bm437 IBM PGC" (CC BY-SA 4.0, see `boot/vid/FONT-LICENSE`), converted by `cargo xtask font`. Uses **clear-and-wrap** or a **RAM shadow text buffer** for scrolling—never reads back from WC/UC MMIO framebuffer memory during row-copy scrolling. `boot-vid` clears and wraps; the kernel's console (`mtoskrnl-hal`, `src/fb.rs`) is a separate copy that scrolls from a shadow text buffer, its `font.bin` also written by `cargo xtask font`.
* **Dual Output & Fatal Screen:** Mirrors diagnostics simultaneously to serial/UART and GOP; renders a high-contrast banner showing error step and hex status code on failure.

---

## 6. Binary Interface Contracts (`base/bootabi`, `base-bootabi`)

All structures live in `#![forbid(unsafe_code)]` `base/bootabi` (**30B**), imported solely by `boot/` and `mtoskrnl/hal/*` + `mtoskrnl/ex`.

### 6.1 `BootInfo` Structure (`#[repr(C)]`, `BOOT_ABI_VERSION = 1`, Exact Size = `176` Bytes)

```rust
pub const BOOT_ABI_VERSION: u32 = 1;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootMemoryKind {
    Usable          = 0, // Free RAM ready for PFN allocator immediately
    BootReclaimable = 1, // Loader code/data, temp buffers; reclaim after Phase 0
    BootBundle      = 2, // RAM boot.bnd payload; reclaim after Phase 1 mounts C:\
    KernelImage     = 3, // mtoskrnl.exe mapped PT_LOAD frames
    PageTables      = 4, // Initial bootloader-built page tables
    FirmwareData    = 5, // ACPI tables, DTB blob, BootInfo, normalized memmap
    FirmwareRuntime = 6, // UEFI Runtime Services / ACPI NVS (do not overwrite)
    Reserved        = 7, // MMIO holes, unusable/defective RAM
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootMemoryRegion { // 24 bytes, 8-byte aligned
    pub phys_start: u64,   // 4 KiB aligned
    pub page_count: u64,   // Number of 4 KiB pages
    pub kind: u32,         // BootMemoryKind
    pub attrs: u32,        // Reserved caching/attribute bits (0 in M1)
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootPixelFormat {
    None     = 0,
    Rgbx8888 = 1,
    Bgrx8888 = 2,
    Bitmask  = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootFramebuffer { // 48 bytes, 8-byte aligned
    pub phys_base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride_pixels: u32,
    pub pixel_format: u32,   // BootPixelFormat
    pub red_mask: u32,       // Populated for Bitmask (else standard channel mask or 0)
    pub green_mask: u32,
    pub blue_mask: u32,
    pub reserved_mask: u32,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlyUartKind {
    None        = 0,
    IoPort16550 = 1, // amd64 COM1 (e.g., 0x3F8)
    Pl011       = 2, // QEMU virt / RPi PL011 MMIO
    MiniUart    = 3, // Raspberry Pi 4 / 400 AUX Mini UART
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootInfo { // 176 bytes, 8-byte aligned, zero implicit padding
    pub abi_version: u32,           // MUST equal BOOT_ABI_VERSION (1)
    pub struct_size: u32,           // size_of::<BootInfo>() == 176
    pub arch: u32,                  // 0 = Amd64, 1 = Aarch64
    pub firmware_kind: u32,         // 0 = Acpi, 1 = DeviceTree, 2 = Both
    pub flags: u32,                 // Reserved (0 in M1)
    pub reserved0: u32,             // MUST be 0

    pub mem_map_ptr: u64,           // Virtual pointer (HHDM) to BootMemoryRegion array
    pub mem_map_len: u64,           // Number of BootMemoryRegion entries

    pub kernel_phys_base: u64,      // Physical start of mtoskrnl.exe load span
    pub kernel_virt_base: u64,      // Higher-half virtual base (fixed v1 arch constant)
    pub kernel_size: u64,           // Total mapped span (4 KiB multiple)
    pub hhdm_offset: u64,           // Virtual base of RAM-only direct physical map

    pub acpi_rsdp_phys: u64,        // 0 if absent
    pub dtb_phys: u64,              // the loader's copy (FirmwareData); 0 if absent

    pub boot_bundle_phys: u64,      // Physical start of MTDB boot.bnd (4 KiB aligned)
    pub boot_bundle_len: u64,       // Total byte size of boot.bnd

    pub framebuffer: BootFramebuffer, // 48 bytes (offset 104..152)

    pub early_uart_phys: u64,       // MMIO base or I/O port number (0 if none)
    pub early_uart_kind: u32,       // EarlyUartKind
    pub early_uart_baud: u32,       // 0 if pre-configured by firmware, else e.g. 115_200

    pub runtime_services_phys: u64, // 0 if absent/unused
}
```

### 6.2 RAM Boot Bundle Format (`boot.bnd` — `MTDB` v1)

Uncompressed little-endian archive packed by `xtask`:
* **`BootBundleHeader` (`#[repr(C)]`, 32 bytes):** `magic: [u8; 4]` = `b"MTDB"`, `version: u32` = `1`, `entry_count: u32`, `header_bytes: u32` (`32 + entry_count * 88`, checked math), `total_bytes: u64`, `reserved: u64` = `0`.
* **`BootBundleEntry` (`#[repr(C)]`, 88 bytes):** `kind: u32` (`1 = SysDriver`, `2 = Dll`, `3 = Exe`, `4 = Blob`), `flags: u32` (bit 0 = boot-critical), `offset: u64` (4 KiB aligned), `size: u64` (`> 0`), `name_len: u16` (`1..=62`), `name: [u8; 62]` (UTF-8, zero-padded, no `\`, `/`, `\0`).
* **Parser:** `base_bootabi::Bundle::parse` (safe, shared by `boot/efi` and the kernel's Phase 1 loader).
* **Validation:** `offset >= header_bytes`, `offset % 4096 == 0`, checked `offset + size <= total_bytes`, no overlapping ranges, valid UTF-8 names, **no duplicate names**.

---

## 7. Architecture-Specific Hand-Off Contracts

### 7.1 `amd64` (`bootx64.efi` — Milestone 1)

* **CPU Mode & Flags:** 64-bit long mode, 4-level PML4, `CLI`, `CLD`, `IA32_EFER.NXE = 1` (mandatory for $\text{W} \oplus \text{X}$), `CR0.WP = 1`.
* **Paging:** Higher-half `mtoskrnl.exe` (`RX`/`R`/`RW` + guard pages), RAM-only `HHDM`, separate MMIO window for GOP framebuffer (`WC`/uncached), temporary identity trampoline page.
* **Entry ABI:** `rdi` = HHDM pointer to `BootInfo`; `rsp` = 16-byte-aligned top of 128 KiB (256 KiB debug) kernel boot stack with unmapped guard page below; `"disable-redzone": true`.
* **Early Serial:** `COM1` (`0x3F8`, `IoPort16550`, 115200 8N1) initialized for both TX and RX (**22B**).
* **Firmware Table:** ACPI 2.0 RSDP (`acpi_rsdp_phys`).

### 7.2 `aarch64` (`bootaa64.efi` — M1 Compile-Check, M2 Raspberry Pi 4 / 400)

* **CPU Check (before `ExitBootServices`):** `ID_AA64MMFR0_EL1.TGran4` must offer 4 KiB granules and `PARange` must be one `TCR_EL1.IPS` takes (`0`–`6`); at EL2, `HCR_EL2.E2H` must be clear. Firmware running EL2 with VHE is refused with `[BOOT-ERR] check cpu` rather than switched out of in place: the Pi 4 / 400's Cortex-A72 (ARMv8.0) has no VHE.
* **Exception Level Drop (EL2 -> EL1h):**
  * Detect `CurrentEL`. If in EL2 (E2H already known clear): set `HCR_EL2.RW = 1`, configure `CNTHCTL_EL2` (`EL1PCTEN | EL1PCEN`), zero `CNTVOFF_EL2`, configure `MDCR_EL2` and `CPTR_EL2` (no FP/debug traps), ensure `SCTLR_EL1` starts cleanly before enabling kernel MMU, install a safe early `VBAR_EL1` halt stub, set `SPSR_EL2 = 0b00101` (EL1h, `DAIF` masked), set `ELR_EL2 = el1_entry`, and execute `eret`.
* **MMU & Attributes:** Validate `ID_AA64MMFR0_EL1.TGran4` (4 KiB granule supported) and `PARange`. Configure `MAIR_EL1` (Normal Write-Back RAM vs. Normal Non-Cacheable / Device-nGnRnE MMIO), `TCR_EL1`, `TTBR1_EL1` (higher-half `mtoskrnl.exe` with `UXN`/`PXN` + RAM-only HHDM + **separate MMIO region** for framebuffer & UART), and temporary `TTBR0_EL1` identity trampoline.
* **Cache Coherency:** Clean D-cache lines for `mtoskrnl.exe`, `BootInfo`, `boot.bnd`, and page tables to Point of Unification; `ic iallu`; `tlbi vmalle1`; `dsb sy; isb`.
* **Entry ABI:** `x0` = HHDM pointer to `BootInfo`; `sp` = 16-byte-aligned top of 128 KiB (256 KiB debug) kernel boot stack with guard page below.
* **Device Tree Copy:** Before `ExitBootServices` the loader copies the firmware's DTB into its own pages, tagged `FirmwareData` in the memory map, and passes that copy as `dtb_phys`: the firmware may leave the DTB in boot-services memory, which the kernel frees, and the kernel reads the tree again in Phase 1 (`\dev\dt`).
* **Early Serial Discovery (31A):** Parse DTB via `base_rtl::fdt` (`#![forbid(unsafe_code)]`) to discover `Pl011` (`arm,pl011`) or `MiniUart` (`brcm,bcm2835-aux-uart`): `/chosen` `stdout-path` if it names one, else the first in the tree. Its `reg` is translated through the buses' `ranges` (`base_rtl::fdt::translate`): the Pi's UARTs sit at bus addresses `0x7e...`, seen by the CPU at `0xfe...`. The UART is used as the firmware set it up (`early_uart_baud = 0`): PL011 waits on `FR.TXFF`, the Mini UART on `AUX_MU_LSR` bit 5 (transmitter empty). Zero hardcoded board addresses.
* **Raspberry Pi 4 / 400 firmware:** the Pi UEFI firmware on the microSD card must hand over a device tree (Advanced Configuration: System Table Selection `DeviceTree` or `ACPI+DeviceTree`); it starts the loader at EL2 from `\EFI\BOOT\BOOTAA64.EFI` on the USB 3 SSD. `cargo xtask test-qemu -a` boots the same way: AAVMF at EL2 (`virt,virtualization=on`, `cortex-a72`) with only a device tree (`acpi=off`).

---

## 8. Error Handling & Diagnostics

* **Pre-`ExitBootServices`:** Print `[BOOT-ERR] <step>: <reason> (status=0x...)` to serial and `boot-vid`, then halt (`hlt` / `wfe`). Never silently drop back to the UEFI shell.
* **Key Error Cases:** Missing `\MTOS\mtoskrnl.exe` or `boot.bnd`; `base_rtl::elf64` failure (including wrong `MT_KIND_*`, `RWX`, `DT_REL`, overlapping `PT_LOAD`); corrupt/overlapping/duplicate `MTDB` entries; missing ACPI RSDP (`amd64`) or DTB (`aarch64`); unsupported 4 KiB granule, unknown `PARange` or firmware at EL2 with VHE on `aarch64`; `ExitBootServices` retry exhaustion; insufficient contiguous RAM.
* **Post-`ExitBootServices`:** No UEFI calls allowed; draw fatal banner directly via mapped framebuffer or emit raw serial bytes, then halt forever.

---

## 9. Verification Gates & Milestone Alignment

Matches `mtos_roadmap.md`:
* `cargo xtask check-deps`: Confirms `base-bootabi` has zero deps, `boot/vid` -> `base-bootabi`, and `boot/efi` -> `{boot-vid, base-bootabi, base-rtl, base-abi}`.
* `cargo xtask check-safety`: Confirms `#![forbid(unsafe_code)]` on `base/bootabi`, `SAFETY.md` and `unsafe` deny lints on `boot/{vid,efi}`.
* `cargo xtask build --arch amd64`: Produces `bootx64.efi`, packs `boot.bnd` (`sys-virtio-blk.sys`, `sys-fat.sys`), builds single GPT FAT32 image (**23B**).
* `cargo xtask check-aarch64`: Compile-checks `bootaa64.efi` (`aarch64-unknown-uefi`, **11A**).
* `cargo xtask test-qemu`: Boots QEMU/OVMF `amd64`, asserts `"MTOS boot ok"` (Slice 2), and full boot to `cmd.exe` (Slice 6).
