# MT-DOS On-Disk File Layout Design & Requirements Specification

| Field | Value |
| :--- | :--- |
| **System Name** | MT-DOS (*DOS for Modern Times*) |
| **Primary Volume** | `C:\` (shared GPT FAT32 ESP/system partition in M1/M2) |
| **Document Version** | 1.0 |
| **Primary Audience** | Human maintainers and AI coding agents implementing MT-DOS |
| **Filesystem Driver** | `sys-fat.sys` (Ring 0, minimal MBR/GPT + FAT32/VFAT LFN) |
| **Namespace Manager** | `doskrnl-ns` (Plan 9-style mounts & union bind mounts) |

**Companion Documents:**
* **Overall philosophy, constraints, DAG, ELF64 & `base-proto`:** `mtdos-design.md`
* **Runtime library (`dos.dll`), loader & C ABI:** `dosdll-design.md`
* **Kernel internals, HAL, subsystems, drivers & boot sequence:** `doskrnl-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Ordered slices, verification gates & Milestones 1–3:** `roadmap.md`

---

## 1. Purpose, Scope & Design Philosophy

This document defines the canonical on-disk directory layout for MT-DOS system volumes (`C:\`) and specifies how physical directories map into the per-process Plan 9-style virtual namespace (`\lib\`, `\bin\`, `\drv\`, `\cfg\`).

Core design principles:
1. **Windows Familiarity Without Legacy Baggage:** Top-level folders (`\DOS\`, `\Programs\`, `\ProgramData\`, `\Home\`) feel immediately intuitive to Windows users without emulating `C:\Windows\System32\`, WinSxS, Registry hives, or legacy DLL names (`ntdll.dll`, `kernel32.dll`).
2. **Efficient, Flat Union Binding:** `doskrnl-ns` resolves union directories by walking `Vec<MountTarget>` sequentially (`Before` $\rightarrow$ existing $\rightarrow$ `After`) via `Twalk`. Keeping OS directories flat, symmetric, and purpose-specific bounds union lookup cost to 1–2 `MountTarget` probes per virtual prefix.
3. **Immutable OS Core vs. Mutable Overlays:** System-managed binaries, libraries, drivers, and default configs reside under `C:\DOS\`. Local overrides, updates, and machine-wide additions reside in matching folders under `C:\ProgramData\`.
4. **Single-User Simplicity (M1):** Multi-user accounts, SIDs, ACLs, and `\Users\<User>\` trees are explicitly out of scope for Milestone 1; user data lives cleanly under `C:\Home\`.
5. **Third-Party Isolation:** Installed third-party applications live in self-contained folders under `C:\Programs\<AppName>\` so they never pollute OS directories or bloat global union bind lists.
6. **FAT32 & UEFI Compatibility:** `\EFI\BOOT\` remains untouched for UEFI firmware, and most directory names fit native 8.3 limits (with VFAT LFN already supported by `sys-fat.sys` for `ProgramData` and `Documents`).

### 1.1 Explicitly Out of Scope (Milestone 1)
* Multi-user profile trees (`\Users\<User>\`, `AppData\`, per-user ACLs/SIDs).
* Windows Registry hives, `.LOG` files, COM/RPC metadata, or WinSxS side-by-side stores.
* NTFS support or separate ESP vs. OS partitions (M1/M2 use a single shared GPT FAT32 partition).
* Mandatory side-by-side executable-directory DLL fallback in `dosdll-ldr` (`DT_NEEDED` lookups remain strictly under `\lib\`).
* Dedicated on-disk `\Temp\` directory (deferred until a RAM-backed temporary filesystem server is specified).

---

## 2. Canonical On-Disk Layout (`C:\`)

```text
\EFI\BOOT\
  BOOTX64.EFI                  # amd64 UEFI bootloader (PE32+)
  BOOTAA64.EFI                 # aarch64 UEFI bootloader (PE32+)

\DOS\                          # OS core (immutable / system-managed)
  doskrnl.exe                  # ELF64 kernel (MT_KIND_KRNL)
  boot.bnd                     # RAM boot bundle (MTDB v1)
  Programs\                    # sm.exe, cmd.exe, core utilities (util-*.exe)
  Library\                     # dos.dll and base shared *.dlls
  Drivers\                     # sys-*.sys and udrv-*.exe
  Config\                      # Default/base drivers.toml, mounts, net.toml

\Programs\                     # Installed third-party apps (one folder per app)
  <AppName>\
    <AppName>.exe
    *.dll                      # App-local data/assets (runtime DLLs via LdrLoad/\lib\)

\ProgramData\                  # Machine-wide mutable state & local overrides
  Config\                      # Local overrides for drivers.toml, mounts, net.toml
  Drivers\                     # Locally added / updated drivers
  Library\                     # Machine-wide extra *.dlls

\Home\                         # Single-user personal files
  Documents\
  Music\
```

---

## 3. Directory Contracts & Requirements

| On-Disk Path | Mutability | Owner / Consumer | Contents & Rules |
| :--- | :--- | :--- | :--- |
| `\EFI\BOOT\` | Read-only at runtime | UEFI Firmware | `BOOTX64.EFI`, `BOOTAA64.EFI`. Must never be moved or renamed. |
| `\DOS\` | Immutable (OS-managed) | `boot-efi`, `doskrnl-ex` | Holds `doskrnl.exe` and `boot.bnd`. Replaces the legacy `\MT-DOS\` root. |
| `\DOS\Programs\` | Immutable (OS-managed) | `doskrnl-ex`, `sm.exe`, `cmd.exe` | Holds `sm.exe`, `cmd.exe`, and bundled `util-*.exe` tools. Bound into `\bin\`. |
| `\DOS\Library\` | Immutable (OS-managed) | `doskrnl-mm`, `dosdll-ldr` | Holds `dos.dll` (cached by kernel Phase 1) and base shared `*.dll`s. Bound into `\lib\`. |
| `\DOS\Drivers\` | Immutable (OS-managed) | `sm.exe`, `doskrnl-drv` | Holds base `sys-*.sys` (e.g., `sys-ps2kbd.sys`) and `udrv-*.exe`. Bound into `\drv\`. |
| `\DOS\Config\` | Immutable (OS-managed) | `sm.exe` | Default `drivers.toml`, `mounts`, and `net.toml`. Bound into `\cfg\`. |
| `\Programs\` | User/installer writable | User, installers | Self-contained third-party applications under `\Programs\<AppName>\`. Never union-bound globally. |
| `\ProgramData\` | Mutable (system-wide) | `sm.exe`, admin tools | Flat override mirrors of `\DOS\{Config,Drivers,Library}\`. |
| `\Home\` | Mutable (user) | User, apps | Single-user personal data root (`Documents\`, `Music\`). |

### 3.1 Immutable Core Rule
* Operating system components and user applications **MUST NOT** write directly into `C:\DOS\` during normal operation.
* Configuration edits, extra shared libraries, and updated/added drivers **MUST** be placed in the corresponding directory under `C:\ProgramData\`.

---

## 4. Namespace & Union Binding Integration

`doskrnl-ns` resolves paths using a 5-step lookup with longest-prefix matching against `MountTable` (keys ASCII-lowercased, remainder case preserved). To maximize `Twalk` efficiency, MT-DOS binds flat, symmetric directory pairs rather than deep directory trees.

### 4.1 Boot-Time Union Bindings

| Virtual Prefix | Bound Targets (in `Twalk` order) | `DOS_BIND_CREATE` (`0x10`) Target | Purpose |
| :--- | :--- | :--- | :--- |
| `\lib\` | `C:\ProgramData\Library\` $\rightarrow$ `C:\DOS\Library\` | `C:\ProgramData\Library\` (optional) | System & extra shared DLL resolution for `dosdll-ldr` (`DT_NEEDED`). |
| `\bin\` | `C:\DOS\Programs\` | None (read-only overlay) | Direct `PATH`-free lookup for core utilities and shell commands. |
| `\drv\` | `C:\ProgramData\Drivers\` $\rightarrow$ `C:\DOS\Drivers\` | `C:\ProgramData\Drivers\` | Non-boot Ring 0 (`sys-*.sys`) and Ring 3 (`udrv-*.exe`) driver loading. |
| `\cfg\` | `C:\ProgramData\Config\` $\rightarrow$ `C:\DOS\Config\` | `C:\ProgramData\Config\` | Override-first configuration resolution for `sm.exe`. |

*Note:* `DosBind` uses **snapshot semantics** at bind time (cloning `root_fid` via `Twalk(nwname = 0)`). If a `C:\ProgramData\<Subdir>\` directory does not yet exist during early bring-up, the binder **MUST** either skip the missing overlay target or bind only the `C:\DOS\<Subdir>\` base target so boot does not fail.

### 4.2 Override Semantics (`DOS_BIND_BEFORE` + `DOS_BIND_CREATE`)
* Binding `C:\ProgramData\Config\` with `DOS_BIND_BEFORE | DOS_BIND_CREATE` onto `\cfg\` ensures:
  * **Reads:** Check `C:\ProgramData\Config\` first; on miss, fall through transparently to defaults in `C:\DOS\Config\`.
  * **Creates:** Route new files to `C:\ProgramData\Config\` automatically while keeping `C:\DOS\Config\` conceptually read-only.
* The same pattern applies symmetrically to `\drv\` and `\lib\`.

### 4.3 `PATH`-Free Execution & App Isolation
* Because `\DOS\Programs\` is bound to `\bin\`, `cmd.exe` and scripts resolve system utilities with a single `DosWalk("\bin\<tool>.exe")` rather than scanning semicolon-delimited `PATH` strings.
* Third-party apps in `C:\Programs\<AppName>\` are executed by explicit path (or future app shortcuts) and are **not** appended to `\bin\` or `\lib\`, preventing linear `Twalk` slowdowns as more apps are installed.

---

## 5. Naming, Case & Filesystem Constraints

1. **Path Separators:** All paths strictly use backslash (`\`). Forward slash (`/`) and embedded `\0` are rejected by `doskrnl-ns` with `DOS_ERR_INVALID_ARG`.
2. **Case Handling:**
   * `doskrnl-ns` ASCII-lowercases mount keys for prefix matching (so `\DOS\Library\`, `\dos\library\`, and `\Dos\Library\` all match identically).
   * Original case is preserved below the mount point for case-sensitive servers.
   * `sys-fat.sys` matches FAT32 filenames ignoring ASCII case.
3. **8.3 & VFAT LFN Compatibility:**
   * `DOS`, `Programs`, `Library`, `Drivers`, `Config`, `Home`, and `Music` all fit standard 8.3 directory entries without LFN overhead.
   * `ProgramData` and `Documents` use standard VFAT long filenames (`BASE~N.EXT` alias generated by `sys-fat.sys`).
4. **Reserved DOS Names:** Files or directories named `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, or `LPT1`–`LPT9` (with or without extension) and trailing dots/spaces **MUST** be rejected by `sys-fat.sys` with `DOS_ERR_INVALID_ARG`.

---

## 6. Component Updates & Migration from Legacy Layout

Transitioning from the legacy flat layout (`\MT-DOS\`, `\sys\`, `\bin\`, `\lib\`, `\drv\`, `\cfg\`) requires targeted path updates in four components:

| Component | Legacy Path | New Canonical Path |
| :--- | :--- | :--- |
| **`boot-efi`** | `\MT-DOS\doskrnl.exe`, `\MT-DOS\boot.bnd` | `\DOS\doskrnl.exe`, `\DOS\boot.bnd` |
| **`doskrnl-ex` (Phase 1)** | Cache `C:\lib\dos.dll`; bind `\lib\` $\rightarrow$ `C:\lib\` | Cache `C:\DOS\Library\dos.dll`; bind `\lib\` $\rightarrow$ `[C:\ProgramData\Library\,] C:\DOS\Library\` |
| **`doskrnl-ex` (Phase 1)** | Spawn `C:\sys\sm.exe` | Spawn `C:\DOS\Programs\sm.exe` |
| **`sm.exe`** | Read `C:\cfg\{drivers.toml,mounts,net.toml}`; load `C:\drv\*`; launch `C:\sys\cmd.exe` | Bind/read `\cfg\*` (falling back from `C:\ProgramData\Config\` to `C:\DOS\Config\`); load from `\drv\*`; launch `C:\DOS\Programs\cmd.exe` |
| **`xtask` image builder** | Copy binaries/configs to `\MT-DOS\`, `\sys\`, `\lib\`, `\drv\`, `\cfg\` | Populate `\EFI\BOOT\`, `\DOS\{Programs,Library,Drivers,Config}\`, `\Programs\`, `\ProgramData\{Config,Drivers,Library}\`, `\Home\{Documents,Music}\` |

*(No changes are required in `dosdll-ldr`, `doskrnl-ns`, or `base-abi` because they already operate on virtual namespace prefixes like `\lib\` rather than hardcoded physical drive paths.)*

---

## 7. Verification Gates

To verify compliance with this layout across automated builds and QEMU tests:
* **`cargo xtask build --arch amd64`:** Produces a GPT FAT32 image containing `\EFI\BOOT\BOOTX64.EFI`, `\DOS\doskrnl.exe`, `\DOS\boot.bnd`, `\DOS\{Programs,Library,Drivers,Config}\`, `\Programs\`, `\ProgramData\{Config,Drivers,Library}\`, and `\Home\{Documents,Music}\`.
* **`cargo xtask test-qemu`:**
  * Asserts `boot-efi` loads `\DOS\doskrnl.exe` and `\DOS\boot.bnd`.
  * Asserts `doskrnl-ex` caches `C:\DOS\Library\dos.dll`, binds `\lib\`, and spawns `C:\DOS\Programs\sm.exe`.
  * Asserts `sm.exe` resolves configs through `\cfg\` (including verifying a `C:\ProgramData\Config\` override shadows `C:\DOS\Config\`).
  * Asserts `cmd.exe` launches cleanly from `C:\DOS\Programs\cmd.exe` and lists `C:\`, `\bin\`, `\lib\`, `\drv\`, and `\cfg\`.
