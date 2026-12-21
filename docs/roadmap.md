# MtOS Complete Roadmap

| Field | Value |
| :--- | :--- |
| **Document Version** | 1.1 (Aligned to Specs v2.1 / v1.1 & Decisions `1A`–`33A` / `22B`) |
| **Primary Bring-Up Target** | `amd64` QEMU/OVMF + shared GPT FAT32 disk image (**11A**, **23B**) |
| **CI Compile-Check Target** | `aarch64` QEMU `virt` on every change (**11A**) |
| **Milestone 2 Hardware Target** | Raspberry Pi 400 (`aarch64`, BCM2711 UEFI firmware on microSD, MTOS on a USB 3 SSD) |

**Companion Documents:**
* `mtos-design.md` — Philosophy, hard constraints, DAG, ELF64, `base-proto`, `mtos.h` v1, and `sm.exe`/`cmd.exe`
* `mtdll-design.md` — `mtos.dll` (`mtdll/`), `Ldr*` loader, slab heap, static TLS, and C ABI
* `boot-design.md` — UEFI bootloaders (`bootx64.efi`, `bootaa64.efi`), `BootInfo` (`base-bootabi`), and `boot.bnd` (`MTDB`)
* `mtoskrnl-design.md` — Kernel internals, HAL, global lock ranks, subsystems, `HostApi`/`DriverVtable`, drivers, and boot sequence
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## Verification Gates (`xtask`)

Keep these passing at every step:
- [x] `cargo xtask check-deps` — Zero external crates in `base/` and `mtoskrnl/` (except Option Y `smoltcp` + exact allowlist in `mtoskrnl/sv/net`), strict DAG edges (incl. `base/bootabi`, `base-ring` zero deps, `mtoskrnl-sv-net` → `mtoskrnl-ke-vm`, `drv/` excluded)
- [x] `cargo xtask check-safety` — `#![forbid(unsafe_code)]` on default crates; deny lints + `SAFETY.md` on authorized `unsafe` crates; explicit `unsafe` audit report for `smoltcp` + allowlisted transitives (**24A**)
- [x] `cargo xtask check-elf` — Valid `base_rtl::elf64` 10-point check, `-z separate-code`, $\text{W} \oplus \text{X}$, non-exec `PT_GNU_STACK`, `DT_RELA` only, `PT_NOTE` (`namesz = 5`, exact `MT_KIND_KRNL`/`EXE`/`DLL`/`SYS`), zero `DT_NEEDED`/`PT_TLS`/`DT_INIT_ARRAY`/undefs on `mtoskrnl.exe` & `sys-*.sys`, zero `DT_NEEDED`/`PT_TLS` on `mtos.dll`, and `sm.exe`/`cmd.exe` linking **only `mtos.dll`** (`xtask/src/elf.rs`: `base_rtl::elf64::parse` plus the per-kind rules on both architectures' images `build` and `check-aarch64` leave in `target/`; every exe must have exactly `DT_NEEDED` `mtos.dll`)
- [x] `cargo xtask check-aarch64` — Compile-checks `bootaa64.efi`, `mtoskrnl.exe` (`aarch64` QEMU `virt`), `mtos.dll`, `sys-virtio-blk.sys`, `sys-fat.sys`, `sys-xhci.sys`, `sys-usbstor.sys`, `sm.exe`, `cmd.exe` (excludes `amd64`-only `sys-ps2kbd.sys`, **11A**, **22B**)
- [x] `cargo xtask test-qemu` — Automated `amd64` QEMU/OVMF boot over shared GPT FAT32 image (**23B**) and interactive `COM1` RX smoke tests (**22B**)
- [x] `cargo xtask test-qemu -a` — `aarch64` QEMU `virt` (`cortex-a72`, AAVMF at EL2 like the Pi firmware, `acpi=off`, `ramfb` for GOP) boot from a `usb-storage` disk on `qemu-xhci` through the kernel self-checks, Phase 1 mounting `C:\`, and the same `cmd.exe` session as amd64 over the PL011

---

## Milestone 1 — Boot to `cmd.exe` + Pipe (`amd64` QEMU/OVMF)

Complete slices strictly in order (**Slice 0 → Slice 6**):

### Slice 0 — Scaffolding
- [x] Root workspace `Cargo.toml` and excluded `drv/Cargo.toml`
- [x] Target specs and linker scripts (`tgt/{amd64,aarch64}-unknown-mtos.json`, `tgt/{krnl,dll,exe,sys}.ld`)
- [x] Empty crate tree matching canonical layout (incl. `base/bootabi` per **30B** and `drv/sys/hid/ps2kbd` per **22B**)
- [x] Stub `xtask` (`check-deps`, `check-safety`, `check-elf`, `check-aarch64`)

### Slice 1 — Layer 0 (`base/*`)
- [x] `base-abi` (`MtStatus` incl. `MTOS_ERR_BUFFER_TOO_SMALL`, syscall IDs, `PT_NOTE` tags incl. `MT_KIND_KRNL = 0x4D54_0004` **25A**, `MTOS_CAP_*` **16A**, `MTOS_BIND_CREATE`, `MTOS_WAIT_PRIVATE`/`SHARED` **18A**, flags)
- [x] `base-bootabi` (`base/bootabi` **30B**: `#![forbid(unsafe_code)]`, `BootInfo` = `176` B, `BootFramebuffer` = `48` B w/ `red`/`green`/`blue`/`reserved` masks, `BootMemoryRegion`, `MTDB` v1 structs)
- [x] `base-proto` (7-byte LE codec, `Qid`, length-prefixed `Stat` min `37` B without duplicate `kind`, `ReqCtx { client, tag }` **20A**, `Server` trait, `MAX_MSIZE`, `Tflush`/`Twalk`/`Tcreate`/`Tremove`/`Twrite` `APPEND` rules, `Twstat` sentinels + round-trip & malformed-input unit tests)
- [x] `base-rtl` (phdr-only `elf64` 10-point validator: `p_vaddr + p_memsz` overflow, non-overlapping `PT_LOAD`, `DT_RELA` only, `e_entry` in `RX`, `PT_DYNAMIC`/`PT_NOTE` bounds, `namesz = 5`, exact `MT_KIND_*`, packed unaligned LE `entry_offset`; plus `#![forbid(unsafe_code)]` `base_rtl::fdt` scanner **31A** + malformed-input unit tests)
- [x] `base-ring` (zero deps **33A**, lock-free SPSC/MPSC rings, single-snapshot atomic index reads before masking + `SAFETY.md`)
- [x] `base-kabi` (`#[repr(C)]` `HostApi` v1 with IPC, PCI config R/W, `unmap_mmio`/`dealloc_dma`, DMA align/mask/sync, scoped port I/O **22B**, time, sleep/yield; `DriverVtable` w/ `on_flush` & `on_reply`; `Irql::Passive` contract; `KDRV_ABI_VERSION = 1` **21A**)

### Slice 2 — `mtoskrnl-hal-core` & UEFI Boot
- [x] `mtoskrnl-hal-core` traits (object-safe `HalCpuCore` + static `HalCpu` w/ `set_user_tp` and `copy_from_user`/`copy_to_user` enforcing lower-half VA bounds, nested SMAP/PAN & fault-fixup; `HalPlatform` w/ `EarlyConsole::try_read_byte` **22B**; `HalFirmware` consuming `base-bootabi`)
- [x] `mtoskrnl-hal-cpu-amd64` (paging, `CR3`, `FS.base`, SMAP/fixup, port I/O, syscall trap), `mtoskrnl-hal-plat-vm` (`COM1` TX/RX ring **22B**), and `mtoskrnl-hal-fw-acpi` (RSDP + MADT ISO overrides routing ISA IRQ 1 **22B**)
- [x] Compile-check stubs for `mtoskrnl-hal-cpu-aarch64` and `mtoskrnl-hal-fw-dt` (consuming `base_rtl::fdt` **31A**)
- [x] `boot/vid` (`Rgbx8888`, `Bgrx8888`, `Bitmask` w/ masks, checked blitting, RAM shadow / clear-and-wrap scroll) and `boot/efi` (`bootx64.efi`, `bootaa64.efi` w/ EL2→EL1h drop & `base_rtl::fdt` UART discovery; validates `MT_KIND_KRNL` **25A** & `MTDB` UTF-8/no-dups; RAM-only HHDM + separate MMIO map; 128/256 KiB boot stack; `GetMemoryMap` retry loop resetting `map_size`, `desc_size` stepping, `EfiLoaderData` split) booting QEMU/OVMF to serial `"MTOS boot ok"`

### Slice 3 — Kernel Core (Layers 1–2)
- [x] `mtoskrnl-hal-core` `SpinLock<T>` (IRQL raise/restore, global lock-rank table `10`–`255` + debug assertions)
- [x] `mtoskrnl-ke-vm` (PFN DB, reclaim `BootReclaimable` & drop identity trampoline, page tables, non-blocking non-paged kernel heap as `#[global_allocator]` via `mtoskrnl-ex`, kernel page faults, DMA align/mask/sync, MMIO, kernel bounce buffers for async I/O **17A**)
- [x] `mtoskrnl-ke-ts` (heap-allocated `PerCpu`, threads & queues, scheduler, DPCs, 4-byte-aligned `MTOS_WAIT_PRIVATE` futexes **18A**, per-thread completion rings w/ submit slot reservation **17A**, `SyscallHandler`)
- [x] `mtoskrnl-mm` (VADs, `MtReserveRange`, `desired_addr` `MtMapView`, `MtUnmapView(addr, len)`, eager `Tread` COW file-backed sections **13A**, `MtMapRing`, `mtos.dll` cache slot, reserved `BackingPager` hook per **4A**)
- [x] `mtoskrnl-msg` (auto `Tversion`, `ReqCtx` + `(client, fid)`/`(client, tag)` remapping, ordered `Tflush` settling `old_tag` before `Rflush` **20A**, opaque `section_id` `Tring`/`Rring`, queue/`msize` bounds)
- [x] `mtoskrnl-ns` (split refcounted `MountTable` w/ `root_fid` clone on `MTOS_NS_COPY` from per-process `ProcessIoState` w/ original-case `cwd` & `drive_cwds` **19A**, reject `/` & `\0`, `..` clamping, ASCII case folding **2A**, unions + `MTOS_BIND_CREATE` `MCREATE`, snapshot `MtBind`, `Tcreate` `dir_fid` clone, `Tremove` always clunks + unit tests)
- [x] `mtoskrnl-ps` (`MtCreateProcess` w/ `MTOS_CAP_SPAWN` & drop-only `cap_mask` **16A**, read-only borrowed `exe_fid` checking `MT_KIND_EXE` **25A**, `MTOS_NS_SHARE`/`COPY`/`CLEAN`, deep-copy/rebase `MtStartupInfo`, `MtWaitProcess`/`MtWaitThread`/`MtCloseHandle`, kernel-assisted `MtExitThread` stack/TLS teardown, thread 0 at `LdrInitializeThunk`)

### Slice 4 — Kernel Servers, Driver Loader & M1 `sys-*.sys` (Layers 3–4)
- [x] Built-in `#![forbid(unsafe_code)]` servers: `mtoskrnl-sv-{srv,proc,env,vol,dev,pipe}` (incl. `ReqCtx::client` scoping in `\env\` & `\vol\`, `MtPostSrv` pipe-post support in `\srv\` **15A**, cooked `\dev\cons` fed from polled `COM1` RX **22B**, `ProcessHook` copying `\env\`, `MtPipe`/`MtPostSrv`/`MtMount` syscalls)
- [x] `mtoskrnl-sv-net` (`NetEngine` trait + audited `smoltcp` 0.14 Option Y **24A** on a `127.0.0.1/8` loopback interface; Plan 9 `tcp`/`udp` conversations, `cs`, `ipifc`, `iproute`, `arp`; `xtask` crate/version/`unsafe`-count pinning)
- [x] `mtoskrnl-drv` (**9C** checks, packed LE `entry_offset` spliced by `tgt/sys.ld`, `DriverId` resource & port-I/O allowlist tracker **22B**, $\text{W} \oplus \text{X}$ + guard pages in the `SYS_BASE` window, `flush_icache_range`, 5-step unload quiesce w/ `on_flush`, `\dev\kdrv\` served by `mtoskrnl-drv`, driver client IPC remapped in `mtoskrnl-msg`, `MtLoadDriver`/`MtUnloadDriver`, test driver `sys-test.sys`)
- [x] `mtoskrnl-ex` (Phase 0/1 boot order, `#[global_allocator]`, route page faults to `mtoskrnl-ke-vm`, wire `SyscallHandler`, `EndpointPublisher`, `ProcessHook`, mount `\dev\kdrv`, poller (COM1 + `\net\` ticks); load `boot.bnd` drivers, mount `C:\`, cache `C:\MTOS\Library\mtos.dll`, bind `\lib\` (`[C:\ProgramData\Library\,] C:\MTOS\Library\`), reclaim `BootBundle`, spawn `C:\MTOS\Programs\sm.exe` read-only with `MTOS_CAP_ALL`; self-checks before the boot drivers, `boot: <step>: <error>` and halt on failure)
- [x] `sdk/kdrv` (`export_kdrv!` bridging `base-proto` / `ReqCtx`: `Driver` trait over `Server`, note + entry + vtable, pool `#[global_allocator]`, logging `#[panic_handler]`, safe `Host` over `HostApi` but IRQs; `sys-test.sys` ported)
- [x] Out-of-tree M1 drivers (static `compiler_builtins` + `#[panic_handler]`):
  - [x] `sys-virtio-blk.sys` (VirtIO-PCI on `amd64` + VirtIO-MMIO on `aarch64` **31A**; brings HAL PCI config access and `HostApi` `pci_*`; M1: modern PCI transport, polled, `\srv\blk0\data`; MMIO transport with the aarch64 kernel in M2; `test-qemu` disk on `virtio-blk-pci`)
  - [x] `sys-fat.sys` (channel IPC to `\srv\blk0`, minimal MBR/GPT parser for shared GPT FAT32 image **23B**, `query_time` `mtime_ns`, reserved device name rejection; `sdk-kdrv` `Host::call`, volume opened at first attach, read-write with LFN, no rename; `C:\README.TXT` on the image)
  - [x] `sys-ps2kbd.sys` (`amd64` only, `boot = false`, scoped port `0x60`/`0x64` + IRQ 1 via MADT ISO, Set 1 → UTF-8 → `\srv\kbd0` fed into `\dev\cons`, graceful probe failure on headless **22B**; brings IOAPIC routing and `register_irq`; DPCs `wake` the driver and `on_wake` replies at Passive (`HostApi`/`DriverVtable` gained one entry each); `sdk-kdrv` parks `WOULD_BLOCK`; `mtoskrnl-ex` feeds `kbd0` into `\dev\cons`)

### Slice 5 — `mtos.dll` & `sdk-std`
- [x] `mtdll/{sys,rt,ldr,dll}` exporting full `mtos.h` v1 (**14A**: incl. `MtWaitProcess`, `MtWaitThread`, `MtCloseHandle`, `MtSetCwd`/`MtGetCwd`, `MtWstat`, `MtMapRing`, `MtSetThreadPointer`, `MtPostSrv`, `MtReserveRange`, `desired_addr`/`len`, `cap_mask`) with zero `DT_NEEDED` and zero `PT_TLS` (the empty `PT_TLS` header `tgt/dll.ld` declares counts as none; `DT_SONAME` and entry passed by `xtask`; `tgt/exe.ld`/`dll.ld` map the ELF header and phdrs with the first, read-only `PT_LOAD`)
- [x] `mtdll-rt` (segregated-freelist/slab arena over 64 KiB–1 MiB sections **29A**, static `PT_TLS` + `MtSetThreadPointer`, `MtExitProcess` wrapper running `DT_FINI_ARRAY` before raw exit trap **28A**, `MtAbort` bypassing destructors)
- [x] `mtdll-ldr` (no GOT/`PT_TLS` pre-Step 2, pre-seeded `mtos.dll`, `MtReserveRange` multi-segment mapping **13A**, `\lib\`-only search **27A**, `DF_BIND_NOW`, $\text{W} \oplus \text{X}$ + `PT_GNU_RELRO`, reject circular `DT_NEEDED` w/ `MTOS_ERR_BAD_FORMAT` & return `MTOS_ERR_BUSY` on `LdrUnload(mtos.dll)` **26B**, forbid `PT_TLS` in `LdrLoad` DLLs in M1 **27A**, `DT_INIT_ARRAY`/`DT_FINI_ARRAY`; `usr/ldrtest` stands in for `sm.exe` in `test-qemu` until Slice 6; brings 32 KiB kernel stacks in debug builds for syscalls that nest driver calls)
- [x] `sdk/std` (`#![no_std]` safe wrapper over `mtos.dll`, RAII `MtFid`/`MtHandle`, `GlobalAlloc` over `(ptr, size, align)`; `exe!` gives `#![forbid(unsafe_code)]` programs their note, `_start`, heap and panic handler; wraps what `sm`/`cmd` need: fids, pipes, cwd, bind/mount/post, processes, drivers, time, random, `print!`; `usr/stdtest`, spawned by `ldrtest`, runs it in `test-qemu`)

### Slice 6 — `sm.exe`, `cmd.exe`, Interactive Input & Sign-Off
- [x] `C:\MTOS\Programs\sm.exe` (`#![no_std]` + `sdk-std`, safe TOML parser for `\cfg\drivers.toml` & line parser for `\cfg\mounts` per **3A**, skips `boot = true` & mismatched `arch` **33A**, loads `sys-ps2kbd.sys` gracefully on `amd64` **22B**, launches `C:\MTOS\Programs\cmd.exe` and waits via `MtWaitProcess`; brings `sdk/toml` (one-line TOML subset, flat tables), binds `\cfg\`, `\drv\`, `\bin\` per `fsdir-design.md` §4.1, defaults in `cfg/`)
- [x] `C:\MTOS\Programs\cmd.exe` (`dir`, `type`, `cd` via `MtSetCwd`/`MtGetCwd`, `echo`, `exit`, `a.exe | b.exe` via `MtPipe` + `MtCreateProcess` + `MtWaitProcess`; bare names from `\bin\` only, `fsdir-design.md` §4.3; any number of stages, children `MTOS_NS_COPY`; `sdk-std` gains raw-fid `read`/`write_all`)
- [x] Test binaries `a.exe` / `b.exe` and single GPT FAT32 disk image (**23B**) in `xtask test-qemu` (types a session into `cmd.exe` over `COM1`; `ldrtest.exe`, which spawns `stdtest.exe`, now runs from it)

### Milestone 1 Acceptance Criteria (DoD)
- [x] `check-deps`, `check-safety`, `check-elf`, `check-aarch64`, and `test-qemu` exit `0`
- [x] QEMU/OVMF boots `bootx64.efi` → `mtoskrnl.exe` (`MT_KIND_KRNL`, single-core, SMP-ready `PerCpu` & global lock ranks per **5A**)
- [x] `\proc\`, `\env\`, `\srv\`, `\vol\`, `\pipe\`, and `\net\` (loopback/stub **24A**) respond to `Twalk`/`Topen`/`Tread`/`Tclunk`
- [x] `mtoskrnl-drv` loads `sys-virtio-blk.sys` + `sys-fat.sys` from `boot.bnd` and `mtoskrnl-ns` mounts `C:\` from the shared GPT FAT32 image (**23B**)
- [x] `C:\MTOS\Programs\sm.exe` and `C:\MTOS\Programs\cmd.exe` run linking **only `mtos.dll`** (**8A**)
- [x] Interactive typing works over both `COM1` serial RX (`test-qemu`) and QEMU GUI window (`sys-ps2kbd.sys`, **22B**) (`cargo xtask run`; in M1 `\dev\cons` output, echo included, goes to `COM1` only, so the window shows no output until the M2 GOP framebuffer console)
- [x] `dir C:\` lists `README.TXT`, `EFI`, `MTOS`, `Programs`, `ProgramData`, `Home` (`fsdir-design.md` §2)
- [x] `type C:\README.TXT` prints expected file contents and `cd` updates `cwd` via `MtSetCwd`/`MtGetCwd`
- [x] `dir \vol\` lists `C`
- [x] `a.exe | b.exe` completes cleanly over a full-duplex `MtPipe` with `MtWaitProcess` and EOF teardown

---

## Milestone 2 — Working on Raspberry Pi 4 / 400 (`aarch64`)

Bring MtOS from `aarch64` compile-check up to running interactively on real Raspberry Pi 4 and Pi 400 hardware. The DoD runs on a Pi 400: the Pi UEFI firmware (Device Tree mode) lives alone on the microSD card and boots `\EFI\BOOT\BOOTAA64.EFI` from the shared GPT FAT32 image (**23B**) on a USB 3 SSD, so the path to `C:\` (PCIe → VL805 xHCI → USB mass storage) is Ring 0 `boot.bnd` drivers:

- [x] Complete `mtoskrnl-hal-cpu-aarch64` for live EL1 execution (MMU/page tables, exceptions, timers, `TPIDR_EL0`, cache clean/invalidate for non-coherent DMA **21A**, `svc #0` syscall trap stubs in `mtdll-sys`, PAN + fault-fixup; brings `mtoskrnl-hal`, which hides the target behind one set of names so `mtoskrnl-ex` has no `cfg(target_arch)`, the portable `HalHandlers`/`Trap`/`Irq` hook, GICv2 + IRQL in `GICC_PMR` in the CPU crate, `ldtrb`/`sttrb` user copies with PAN where present, and `test-qemu -a`)
- [x] Complete `mtoskrnl-hal-fw-dt` (consuming `base_rtl::fdt` **31A**) and `mtoskrnl-hal-plat-rpi` (BCM2711 GIC/interrupt controller, timers, clocks, mailboxes incl. the VL805 xHCI reset notify, BCM2711 PCIe root complex behind the HAL PCI config access, `dma_constraints` for the PCIe inbound window below 3 GiB, power/reboot; brings `base_rtl::fdt::translate` through bus `ranges` and `dma-ranges`, PCI config moved from `HalCpuCore` to a registered `HalPlatform`, `alloc_dma` clamped to the platform's limit, PSCI from the DT, the firmware's PCIe setup reused, and unit tests on the firmware's `bcm2711-rpi-400.dtb`; GIC-400 and timer came with the CPU crate, clocks wait for their first user)
- [x] Finalize `bootaa64.efi` (`boot/efi`, `boot/vid`) for Pi 4 / 400 UEFI firmware: EL2→EL1h drop (`HCR_EL2.E2H`, `CNTVOFF_EL2`, `MDCR_EL2`, `CPTR_EL2`, `VBAR_EL1`, `TGran4`/`PARange`), `base_rtl::fdt` UART discovery (`Pl011` / `MiniUart`), separate MMIO/FB map, loaded by the Pi UEFI firmware on microSD from the shared GPT FAT32 image (**23B**) on the USB 3 SSD; brings the pre-exit CPU check (`TGran4`, `PARange`, `[BOOT-ERR]` on EL2 with VHE), the Mini UART, UART addresses translated through the DT's `ranges`, and `test-qemu -a` booting from EL2
- [x] Working early console via Pi UART and GOP framebuffer output (`\dev\cons`) (brings `MiniUart` in `mtoskrnl-hal-plat-rpi`, the kernel's own framebuffer text console in `mtoskrnl-hal` (a copy of `boot-vid`'s drawing scrolling from a shadow text buffer, on both architectures, so `cargo xtask run`'s window now shows `\dev\cons`), and the rank-255 console lock)
- [x] Device tree devices for drivers: a read-only built-in `#![forbid(unsafe_code)]` `\dev\dt` server (`mtoskrnl-sv-dt`, in place of a loadable `sys-dt.sys`), one directory per enabled device with `compatible`, `reg` (CPU physical) and `interrupts` (GIC INTID + trigger); brings `mtoskrnl-hal`'s `dt_devices()` parsed by `mtoskrnl-hal-fw-dt` (ancestor interrupt-parent resolution), `DtDevice`/`DtIrq` in `mtoskrnl-hal-core`, the loader's `FirmwareData` copy of the DTB, and the `sv: dt ok` self-check
- [x] `sys-xhci.sys` (`drv/sys/bus/xhci`, Ring 0, `boot = true`): VL805 xHCI on PCIe, USB 2/3 enumeration, control/bulk/interrupt transfers, publishes `\srv\usb0` (polled, devices found once at load, hubs included with TTs and SuperSpeed hub depth; `\srv\usb0\<slot>\{desc,ep0,ep<n>in,ep<n>out}` with the first configuration set by the driver; brings the `drv: xhci ok` check on QEMU `qemu-xhci` with a hub, a mouse behind it and a USB stick in `test-qemu`)
- [x] `sys-usbstor.sys` (`drv/sys/st/usbstor`, Ring 0, `boot = true`): USB mass storage Bulk-Only Transport (no UAS) + SCSI `READ`/`WRITE(10/16)` over `\srv\usb0`, publishes `\srv\blk0` like `sys-virtio-blk.sys` (`cfg` `usb=<srv>;srv=<name>;dev=auto|<slot>`, disk found at the first `Tattach`, LUN 0, the device's own block size; BOT reset recovery, `REQUEST SENSE` after a failed command; brings a read-only `bsize` file in every blk server, which `sys-fat.sys` requires to be `512`, `sys-xhci.sys` zeroing its DMA pages (the kernel's are not, so a reload ran stale TRBs), and the `drv: usbstor ok` check: `sys-fat.sys` over `blk1` over the USB stick, now a copy of the disk)
- [x] `sys-fat.sys` (`aarch64`) mounting `C:\` from the shared GPT FAT32 image (**23B**) on the USB 3 SSD (the aarch64 `boot.bnd` carries `sys-xhci.sys`, `sys-usbstor.sys` and `sys-fat.sys` as boot-critical; brings ECAM PCI config access on QEMU `virt` from the DT's `pci-host-ecam-generic`, `test-qemu -a` booting from a USB disk on `qemu-xhci`, and Phase 1's `boot: C:\ mounted` line)
- [x] Build `mtos.dll`, `C:\MTOS\Programs\sm.exe`, and `C:\MTOS\Programs\cmd.exe` for `aarch64-unknown-mtos` (the aarch64 image carries the same programs, `mtos.dll`, config and `README.TXT` as amd64's and `test-qemu -a` types the full `cmd.exe` session at the PL011; brings one `xtask build [-a]` over a per-architecture table, `check-elf` on both architectures' images, `sm.exe` printing `sm: starting C:\MTOS\Programs\cmd.exe` before it, and `MtGetRandom`'s `MTOS_ERR_UNSUPPORTED` without `RNDR`, which `stdtest.exe` accepts)
- [x] `sdk/udrv` core helpers for Ring 3 `udrv-*.exe` drivers: Plan 9 pipe-post publishing via `MtPipe` + `MtPostSrv` (**15A**), `MTOS_NS_CLEAN` sandboxes, and `MTOS_CAP_HW_ACCESS` direct-DMA mode (**16A**, **32A** — documented non-DMA-isolated without IOMMU) (brings `MtMapDevice`/`MtAllocDma`/`MtSyncDma` in `mtos.h` v1 over `Device` and `Dma` sections in `mtoskrnl-mm`, RAM refused through `mtoskrnl-ke-vm`'s kept RAM ranges; `sdk-udrv`'s safe `Mmio`, `Dma`, `Device::from_args` and `serve`, so drivers are `#![forbid(unsafe_code)]`; `base_proto::serve`, the one dispatcher, replacing the copies in `mtoskrnl-msg` and `sdk-kdrv`; `sm.exe` starting `ring = "user"` entries in a clean namespace with `hw`, `match = { dt }` and `cfg` as arguments and waiting for their post; `sdk-std`'s `Process::wait_timeout`; and `udrv-test.exe`, mounted at `\utest` and read in both `test-qemu` sessions)
- [x] `udrv-sd.exe` (`drv/usr/st/sd`, Ring 3): BCM2711 EMMC2 SD driver; `sm.exe` mounts the microSD FAT32 partition as `D:\` via `\cfg\mounts` (polled SDHCI by PIO, 32-bit register accesses only, SDSC/SDHC/SDXC at 3.3 V, 4-bit, 25 MHz, `\srv\sd0` with `data` and `bsize`; brings drivers loadable more than once, `\dev\kdrv\<name>.<id>`, `sys-fat.sys`'s `srv=`, `sys-fat.sys` in `C:\MTOS\Drivers\` for the second instance, `fat1`, under `D:\`, and the amd64 `test-qemu` session reading `D:\` from an SDHC card on QEMU's `sdhci-pci`)
- [x] USB & HID input so the Pi 400 built-in keyboard (and Pi 4 USB keyboard/mouse) works in `cmd.exe` (Ring 3 `udrv-kbd.exe`, `udrv-mou.exe` HID class drivers as clients of `\srv\usb0`) (boot protocol; `udrv-kbd.exe` posts `\srv\kbd1` with US layout, Shift, Caps Lock, Ctrl and key repeat; `udrv-mou.exe` posts `\srv\mou0` reading `m <dx> <dy> <buttons> <msec>` lines; brings `\srv\` in every `MTOS_NS_CLEAN` namespace, `drivers.toml` `mount = true` for `MTOS_CAP_MOUNT`, every `kbd<n>`, published or posted, fed into `\dev\cons`, `sdk_udrv::usb`, `sdk_std::sleep`, `test-qemu -a` typing at a QEMU `usb-kbd`, and the aarch64 HAL masking IRQs while it changes the IRQL and `GICC_PMR` together, as a timer interrupt between the two panicked `tick`)
- [x] Ethernet driver (`sys-bcmgenet.sys` or `udrv-genet.exe`) wired to `mtoskrnl-sv-net` via `NetDeviceHook` + live `smoltcp` IPv4 TCP/UDP (**24A**) (`udrv-genet.exe`, Ring 3 and polled, not yet run on a Pi; NICs serve Plan 9-style `\srv\ether<n>\{data,addr}` through `sdk_udrv::ether`, and `mtoskrnl-ex` pumps their frames into `mtoskrnl-sv-net`'s `attach`/`input`/`output` in place of a `NetDeviceHook` trait; brings an Ethernet smoltcp interface per NIC beside loopback, each conversation on the net its destination is reached by, a writable `\net\ipifc` (`add <ifc> <ip>/<prefix> [<gw>]`) that `sm.exe` feeds from a new `\cfg\net`, `\dev\dt`'s `mac` file passed as `mac=`, `udrv-vnet.exe` on virtio-mmio, `dial.exe`, `test-qemu -a` dialing a host listener through QEMU's user networking, and the image's partition grown from 48 to 64 MiB, as the debug exes no longer fit)

### Milestone 2 Acceptance Criteria (DoD)
- [ ] Real Raspberry Pi 400 with the Pi UEFI firmware on microSD boots `bootaa64.efi` → `mtoskrnl.exe` from a USB 3 SSD
- [ ] `sys-xhci.sys` + `sys-usbstor.sys` + `sys-fat.sys` from `boot.bnd` mount `C:\` from the SSD, `udrv-sd.exe` mounts `D:\` from the microSD, and `dir \vol\` lists `C` and `D`
- [ ] `sm.exe` parses `\cfg\drivers.toml`, spawns Ring 3 drivers via `MtPostSrv` (**15A**), and launches `cmd.exe` on screen (framebuffer + UART)
- [ ] Typing commands on the Pi 400 built-in keyboard executes `dir`, `type`, `cd`, and `a.exe | b.exe`
- [ ] `xtask check-deps`, `check-safety`, and `check-elf` pass for `aarch64` builds

---

## Milestone 3 — Remaining Deferred Items

### Custom Primary Filesystem & Partition Split
- [ ] Design custom MtOS primary filesystem specification (no NTFS)
- [ ] Extract partition filter (`sys-part.sys`) from `sys-fat.sys` (**23B**) and split separate ESP and `C:\` partitions
- [ ] Implement custom primary filesystem `.sys` driver and carry it in `boot.bnd` + mount tooling

### Additional Platforms & Hardware Drivers
- [ ] `mtoskrnl-hal-plat-pc` bare-metal `amd64` PC platform HAL (incl. UEFI `SetVirtualAddressMap` if runtime services are used)
- [ ] Ring 0 `sys-*.sys` drivers: `sys-pci`, `sys-nvme`, `sys-ahci`, `sys-e1000e`, `sys-virtio-net`
- [ ] Ring 3 `udrv-*.exe` drivers: `fs/{exfat,iso}`, `net/{e1000,vnet,usb}`, `av/{gpu,aud}`

### Networking & User-Space Utilities
- [ ] `\cfg\net.toml` parsing in `sm.exe`
- [ ] `dns.exe` (`\net\cs` resolver) and `tls.exe` (TLS proxy over `\net\tcp\<id>\data`)
- [ ] IPv6 and DHCP support inside `mtoskrnl-sv-net`
- [ ] Replace `smoltcp` inside `mtoskrnl-sv-net` with an in-house `#![forbid(unsafe_code)]` TCP/IP stack behind `NetEngine`
- [ ] Standalone CLI utilities (`C:\MTOS\Programs\util-{dir,type,copy,mount,bind,ps,ns,drvctl,fmt,chk}.exe`)

### Kernel Maturity & Security
- [ ] Unified kernel/FS page cache via the reserved `BackingPager` trait (**4A** Phase 2, replacing M1 eager `Tread` COW copies)
- [ ] SMP Application Processor (AP) bring-up, multi-core scheduling on `PerCpu`, TLB IPI shootdowns, and multi-core global lock-rank verification (**5A** Phase 2)
- [ ] SHA-256 manifest pinning, Ed25519 signature verification for `sys-*.sys` and `boot.bnd`, and UEFI Secure Boot compatibility (**9C** Phase 2)
- [ ] IOMMU-isolated DMA domains for Ring 3 `udrv-*.exe` drivers upgrading `MTOS_CAP_HW_ACCESS` direct-DMA mode (**32A** Phase 2)
- [ ] Cross-process shared-section futex keying via `MTOS_WAIT_SHARED` (**18A**)

### Language & Standard Library Ecosystem
- [ ] `sdk/crt` optional C runtime targeting `mtos.dll` (malloc size headers for `free(ptr)` over `mtdll-rt` **29A**)
- [ ] Upstream Rust `library/std` PAL (`pal::mtos`, **8A** Phase 2) linking only `mtos.dll`
- [ ] Dynamic TLS (`DTV`, `__tls_get_addr`, `R_AARCH64_TLSDESC`) for runtime `LdrLoad` DLLs (**27A** Phase 2)

### Graphics & Windowing Stack
- [ ] `\dev\draw` and `\dev\mouse` backing servers
- [ ] `sdk/draw` (`sdk-draw`) client library
- [ ] `wm.exe` Plan 9 `rio`-style window manager (`usr/wm`)