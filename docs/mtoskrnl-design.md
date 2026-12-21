# MtOS Kernel Design & Requirements Specification

| Field | Value |
| :--- | :--- |
| **Kernel Binary** | `mtoskrnl.exe` (built from `mtoskrnl/ex`, crate `mtoskrnl-ex`) |
| **Format & Privilege** | ELF64 `ET_DYN` (`MT_KIND_KRNL`, **25A**), Ring 0 (`amd64`) / EL1 (`aarch64`) |
| **Language & Safety** | Rust `#![no_std]`, zero external crates (sole audited Option Y exception: `smoltcp` in `mtoskrnl-sv-net`) |
| **Bring-Up Model** | Single-core execution with SMP-ready `PerCpu` structs, `Irql` tokens & global lock ranks (**5A**) |
| **Driver ABI** | `base-kabi` (`KDRV_ABI_VERSION = 1`), loadable ELF64 `sys-*.sys` modules |
| **Document Version** | 2.1 (Reconciled with Decisions `13A`–`33A` / `22B`) |

**Companion Documents:**
* **Overall philosophy, constraints, DAG, ELF64 & `base-proto`:** `mtos-design.md`
* **Runtime library (`mtos.dll`), loader & C ABI:** `mtdll-design.md`
* **UEFI bootloader, `BootInfo` & RAM boot bundle:** `boot-design.md`
* **Ordered slices, verification gates & Milestones 1–3:** `roadmap.md`
* **On-disk `C:\` layout & namespace union bindings:** `fsdir-design.md`

---

## 1. Kernel Requirements & Hard Constraints

In addition to all global rules in `mtos-design.md`, `mtoskrnl.exe` and its Ring 0 drivers MUST satisfy:

1. **Architecture Isolation:** No architecture-specific registers, instructions, port I/O, page-table constants, interrupt-controller logic, ACPI/DT parsing, or hardcoded physical addresses outside `mtoskrnl/hal/*`. Only the HAL contains architecture-specific code: every crate above it is portable and has no `cfg(target_arch)`, reaching per-architecture values (e.g. `ELF_MACHINE`, `R_RELATIVE`) and bring-up through `mtoskrnl-hal`.
2. **Compiler & Linker Safety (`tgt/`):** `"relocation-model": "pic"`, `"disable-redzone": true` (mandatory on `amd64` Ring 0), `"panic-strategy": "abort"`, `-z separate-code`, `-z max-page-size=4096`, `-z noexecstack`. SIMD/FP disabled unless HAL saves/restores FP state explicitly. Zero `DT_NEEDED`, no `PT_TLS`, no `DT_INIT_ARRAY`.
3. **Strict Memory Protection:** Strict $\text{W} \oplus \text{X}$ (`RX`/`R`/`RW`, never `RWX`) on `mtoskrnl.exe` and every `sys-*.sys` module, with guard pages around `sys-*.sys` regions and below the 128 KiB (256 KiB debug) kernel boot stack.
4. **No Config Parsing in Ring 0 (3A):** Kernel **never** parses TOML or configuration files.
5. **No Path Lookups on Binary Load:** `MtCreateProcess` and `MtLoadDriver` accept open `MtFid` handles only (`exe_fid` borrowed and read-only).
6. **Zero Unnecessary External Dependencies (10B / Opt Y / 24A):** Zero `crates.io` deps in `base/` and `mtoskrnl/` except `smoltcp` (with `default-features = false`, `#![no_std]`) + allowlisted minimal transitive crates strictly inside `mtoskrnl/sv/net`. `xtask check-safety` explicitly audits `smoltcp` and transitives' `unsafe` footprint.
7. **SMP-Ready Data Structures & Global Lock Ranks (5A):** Single-core in M1, using `PerCpu` structs, `Irql` tokens, and the global lock-rank table (Section 4.1) from Day 1.
8. **Out-of-Tree Ring 0 Drivers:** `drv/sys/*` stays excluded from the kernel Cargo workspace, compiles against `base-kabi`, `sdk-kdrv`, `base-proto`, and `base-abi`, and statically provides `compiler_builtins` (`memcpy`/`memset`/`memmove`) + `#[panic_handler]`.
9. **Checked Arithmetic:** All parsing of ELF64, FDT, `base-proto`, partition tables, filesystems, and user buffer sizes uses `checked_add`, `checked_mul`, `checked_sub`.
10. **Kernel `unsafe` Governance:** `mtoskrnl/{msg,ns,ps}` and all `mtoskrnl/sv/*` crates declare `#![forbid(unsafe_code)]`. Authorized `unsafe` crates enable `#![deny(unsafe_op_in_unsafe_fn)]`, `#![deny(clippy::undocumented_unsafe_blocks)]`, and `#![deny(clippy::missing_safety_doc)]`, document every block/fn, and maintain `SAFETY.md`.

---

## 2. Kernel Layering & Cycle-Breaking Architecture

### 2.1 Kernel Crate Stack (Layers 0–4)

| Layer | Crates | Responsibility | `unsafe` Policy |
| :--- | :--- | :--- | :--- |
| **Layer 0c–0d** | `mtoskrnl-hal-core`, `mtoskrnl-hal-cpu-{amd64,aarch64}`, `mtoskrnl-hal-fw-{acpi,dt}`, `mtoskrnl-hal-plat-{pc,vm,rpi}` | CPU, Platform & Firmware traits; `Irql` spinlocks + global lock-rank checks; `base-bootabi` consumer; MADT ISO (**22B**), `base_rtl::fdt` (**31A**), COM1 RX (**22B**) | Minimal audited (`SAFETY.md`) |
| **Layer 0e** | `mtoskrnl-hal` (`mtoskrnl/hal`) | The target's CPU crate, firmware tables and platform behind one set of names, so nothing above the HAL has a `cfg(target_arch)` | Minimal audited (`SAFETY.md`) |
| **Layer 1a** | `mtoskrnl-ke-vm` (`mtoskrnl/ke/vm`) | PFN DB, page tables, non-blocking kernel heap (the kernel's global allocator), DMA (align/mask/sync), MMIO, async bounce buffers (**17A**) | Minimal audited (`SAFETY.md`) |
| **Layer 1b** | `mtoskrnl-ke-ts` (`mtoskrnl/ke/ts`) | `PerCpu` scheduler (heap-allocated threads and queues), DPC queues, private futexes (**18A**), per-thread completion rings (**17A**) | Minimal audited (`SAFETY.md`) |
| **Layer 2a** | `mtoskrnl-mm` (`mtoskrnl/mm`) | User VADs, `MtReserveRange` (**13A**), eager `Tread` COW file-backed sections (**13A**), `mtos.dll` cache, `BackingPager` hook | Minimal audited (`SAFETY.md`) |
| **Layer 2b** | `mtoskrnl-msg` (`mtoskrnl/msg`) | Tagged `base-proto` routing, `ReqCtx`, `fid`/`tag` remapping (**20A**), ordered `Tflush`, auto `Tversion` | `#![forbid(unsafe_code)]` |
| **Layer 2c** | `mtoskrnl-ns` (`mtoskrnl/ns`) | Refcounted `MountTable` + per-process `ProcessIoState` (**19A**), union dirs, `MCREATE`, `/` rejection, 5-step walk | `#![forbid(unsafe_code)]` |
| **Layer 2d** | `mtoskrnl-ps` (`mtoskrnl/ps`) | Processes, threads, `cap_mask` (**16A**), `MtStartupInfo` deep-copy/rebase, kernel-assisted thread teardown | `#![forbid(unsafe_code)]` |
| **Layer 3** | `mtoskrnl-drv` (`mtoskrnl/drv`) | `sys-*.sys` ELF64 loader, 9C MVP validator, resource & port-I/O tracking (**22B**), 5-step unload | Minimal audited (`SAFETY.md`) |
| **Layer 3** | `mtoskrnl-sv-{srv,proc,env,vol,dev,dt,pipe,net}` | Built-in Ring 0 `base-proto` servers | `#![forbid(unsafe_code)]` |
| **Layer 4** | `mtoskrnl-ex` (`mtoskrnl/ex`) | Composition root, Phase 0/1 boot, `set_cpu` & trait-hook wiring | Minimal audited (entry/init only) |

### 2.2 Cycle-Breaking Trait Hooks (Wired Once in `mtoskrnl/ex`)

| Lower Crate (defines trait) | Trait Name | Higher Crate (implements) | Purpose |
| :--- | :--- | :--- | :--- |
| `mtoskrnl-ke-ts` | `SyscallHandler` | `mtoskrnl-ex` | Routes trapped `Mt*` calls without `ke -> ps/ns/msg` edges. |
| `mtoskrnl-mm` | `BackingPager` | *(Phase 2 FS bridge)* | Reserved hook for unified page-cache paging (**4A**; unused in M1 per **13A**). |
| `mtoskrnl-drv` | `EndpointPublisher` | `mtoskrnl-sv-srv` (wired in `mtoskrnl-ex`) | Publishes a driver's channel as `\srv\<name>`, looks names up for `open_channel`, delists at unload. |
| `mtoskrnl-drv` | `IrqRouter` | `mtoskrnl-ex` | Routes a driver's ISA IRQ (MADT overrides) to a device slot through the HAL's IOAPIC, and masks it again at unload. |
| `mtoskrnl-ps` | `ProcessHook` | `mtoskrnl-ex` | Told of every process start and end: gives a child a copy of its parent's `\env\` and frees it on exit. |
| `mtoskrnl-sv-net` | `attach`/`input`/`output` (no trait needed) | `mtoskrnl-ex` (**24A**) | A pump thread per NIC (`\srv\ether<n>`, from `udrv-*.exe` or `sys-*.sys`) moves frames between its `data` and `mtoskrnl-sv-net`. |
| `mtoskrnl-sv-net` | `NetEngine` *(internal)* | `SmoltcpEngine` *(M1–M4)* | Encapsulates `smoltcp` (Option Y) for drop-in future replacement. |

---

## 3. Hardware Abstraction Layer (`mtoskrnl/hal/core`)

### 3.1 The CPU Trait & User-Access Safety

`HalCpuCore` is one object-safe trait. `mtoskrnl-ex` registers the CPU once with `set_cpu`, and portable crates (`SpinLock`, `mtoskrnl-ke-vm`, `mtoskrnl-ke-ts`) reach it through `cpu() -> &'static dyn HalCpuCore`, so none of them depends on an arch crate. A thread's saved context is just its kernel stack pointer: `switch_stack` pushes the callee-saved registers (and the interrupt flag) on the old stack, and `init_stack` lays out a fresh one.

```rust
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(pub u64);

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VirtAddr(pub usize);

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CpuId(pub u32);

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Irql { Passive = 0, Apc = 1, Dispatch = 2, Device = 3, High = 4 }

pub struct Prot { pub write: bool, pub exec: bool, pub user: bool, pub device: bool }
pub type FrameAlloc<'a> = &'a mut dyn FnMut() -> Option<PhysAddr>; // zeroed HHDM pages
pub type ThreadEntry = extern "C" fn(arg: usize) -> !;

pub trait HalCpuCore: Sync {
    fn arch(&self) -> ArchKind;
    fn current_cpu_id(&self) -> CpuId;
    fn current_irql(&self) -> Irql;
    /// # Safety: Caller MUST restore prior Irql in LIFO order on the same CPU.
    unsafe fn raise_irql(&self, new_irql: Irql) -> Irql;
    /// # Safety: old_irql MUST match the paired raise_irql return value on this CPU.
    unsafe fn lower_irql(&self, old_irql: Irql);
    fn halt(&self);
    fn pause(&self);
    fn flush_tlb_page(&self, va: VirtAddr);
    fn flush_tlb_all(&self);
    fn flush_icache_range(&self, va: VirtAddr, len: usize);
    fn clean_dcache_range(&self, va: VirtAddr, len: usize);
    fn inv_dcache_range(&self, va: VirtAddr, len: usize);
    fn get_random(&self, out: &mut [u8]) -> Result<usize, MtStatus>;
    /// Scoped port I/O (amd64 only; returns MTOS_ERR_UNSUPPORTED on aarch64) (22B).
    /// # Safety: Caller (mtoskrnl-drv) MUST verify port belongs to driver's allowlist.
    unsafe fn port_read_u8(&self, port: u16) -> Result<u8, MtStatus>;
    /// # Safety: Caller MUST verify port belongs to driver's allowlist.
    unsafe fn port_write_u8(&self, port: u16, val: u8) -> Result<(), MtStatus>;

    /// Nanoseconds since clock calibration (amd64: TSC calibrated against the PIT).
    fn monotonic_ns(&self) -> u64;
    /// Dispatch interrupt on this CPU, delivered once its IRQL drops below Dispatch.
    fn request_dispatch(&self);

    /// Clears the lower half of the boot root and gives every upper-half top-level
    /// slot a table, so address spaces share the kernel half by copying it once.
    unsafe fn init_kernel_space(&self, root: PhysAddr, alloc: FrameAlloc) -> Result<(), MtStatus>;
    unsafe fn map_page(&self, root: PhysAddr, va: VirtAddr, pa: PhysAddr, prot: Prot, alloc: FrameAlloc) -> Result<(), MtStatus>;
    unsafe fn unmap_page(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr>;
    unsafe fn translate(&self, root: PhysAddr, va: VirtAddr) -> Option<PhysAddr>;
    /// # Safety: root_table MUST be a valid aligned page-table hierarchy mapping the kernel half.
    unsafe fn switch_address_space(&self, root_table: PhysAddr);
    /// A fresh user root shares the kernel half; free_user_space hands its lower-half tables back.
    unsafe fn init_user_space(&self, root: PhysAddr, kernel_root: PhysAddr);
    unsafe fn free_user_space(&self, root: PhysAddr, free: &mut dyn FnMut(PhysAddr));
    /// Kernel stack for traps and syscalls from Ring 3 (amd64: TSS.rsp0 + SYSCALL stack).
    fn set_kernel_stack(&self, top: VirtAddr);
    /// iretq/eret to user mode at entry with stack and the first two argument registers.
    unsafe fn enter_user(&self, entry: usize, stack: usize, a0: usize, a1: usize) -> !;

    /// Lays out a fresh kernel stack so the first switch_stack to the result calls entry(arg).
    unsafe fn init_stack(&self, top: VirtAddr, entry: ThreadEntry, arg: usize) -> usize;
    /// # Safety: at Irql::Dispatch, no spinlock held; next is a saved or fresh stack pointer.
    unsafe fn switch_stack(&self, prev: *mut usize, next: usize);

    /// Sets thread-pointer base (amd64 FS.base / aarch64 TPIDR_EL0) for user thread (14A).
    /// # Safety: Caller sets only for the currently executing user thread context.
    unsafe fn set_user_tp(&self, tp: usize);
    /// Validated user copy: enforces lower-half user VA bounds check, nested SMAP (AC) /
    /// PAN save-and-restore, and fault-fixup table so bad user pointers return MTOS_ERR_ACCESS
    /// rather than panicking the kernel.
    fn copy_from_user(&self, dst: &mut [u8], user_va: VirtAddr) -> Result<(), MtStatus>;
    fn copy_to_user(&self, user_va: VirtAddr, src: &[u8]) -> Result<(), MtStatus>;
}

pub fn set_cpu(c: &'static &'static dyn HalCpuCore);
pub fn cpu() -> &'static dyn HalCpuCore;
```

Traps, interrupts and system calls reach the kernel through one portable hook: `mtoskrnl-ex` registers a `HalHandlers` (`trap(&Trap)`, `irq(Irq, from_user)`, `syscall(nr, [usize; 6]) -> usize`) with `set_handlers`. A `Trap` carries a `TrapKind` (`PageFault`, `DoubleFault` on amd64 only, `Other`), the architecture's code and detail (amd64 vector and error code; aarch64 `ESR_EL1.EC` and `ESR_EL1`), the pc, the faulting address and whether user mode trapped; an `Irq` is `Timer`, `Dispatch` or `Device(slot)`. The HAL decodes the syscall registers (amd64 `rax` + `rdi, rsi, rdx, r10, r8, r9`; aarch64 `x8` + `x0`–`x5`).

`mtoskrnl-hal` (`mtoskrnl/hal`) picks the target's CPU crate, firmware tables and platform, and gives the kernel the same names on each: `ELF_MACHINE` and `R_RELATIVE` (for the `mtoskrnl-ps` and `mtoskrnl-drv` loaders), and for `mtoskrnl-ex` `CPU`, `HZ`, `early(info)` (registers the CPU, starts the `BootInfo` console), `console()` (the early console: output to the `BootInfo` UART (16550, PL011 or the Pi's Mini UART) and to the GOP framebuffer, input from the UART), `init(info, out)` (trap tables; MADT or DT), `boot_root()`, `init_interrupts(map)` (maps the IOAPIC or GIC through `vm::map_mmio`), `init_timer()`, `enable_interrupts()`, `init_platform(map, dma, out)` (brings up the board and registers it as the `HalPlatform`: a PC on amd64; on aarch64 a Raspberry Pi 4 / 400 when the DT root is `brcm,bcm2711`, else QEMU `virt`), `intc_version()`, `route_irq(irq, slot)`/`unroute_irq(irq)` (amd64: an ISA IRQ through the MADT overrides; aarch64: a GIC SPI's INTID, level-triggered), `dt_devices()` (once the heap is up: every enabled device-tree node with a `compatible` but the root, as `mtoskrnl-hal-core` `DtDevice`s (path, compatible strings, reg windows translated through the buses' `ranges`, GIC interrupts with their trigger), parsed by `mtoskrnl-hal-fw-dt` from the bootloader's copy of the DTB; a node's interrupt parent is its `interrupt-parent`, else the nearest ancestor that is an interrupt controller or names one, and only three-cell GIC specifiers are kept (no `interrupts-extended` or `interrupt-map`); empty on amd64), and the self-checks' user-mode code (`user_test()`, `USER_UNDEF`).

**aarch64 (`mtoskrnl-hal-cpu-aarch64`):** EL1h on `SP_EL1`. TTBR1 keeps the kernel half; TTBR0 is narrowed to 47 bits (`T0SZ = 17`, ending at `USER_VA_END`) and holds only user tables, all ASID 0, with non-global user leaves dropped on every switch. Vectors save the whole register file and refuse to push into a kernel stack's guard, reporting the overflow from a static stack. GICv2 (GIC-400, also QEMU `virt`'s default) lives in the CPU crate like amd64's LAPIC: the `Irql` is mirrored into `GICC_PMR`, the virtual timer's PPI 27 and the dispatch SGI share a priority below devices, so `Dispatch` holds both pending and `Device` holds devices. The clock is `CNTVCT_EL0` at `CNTFRQ_EL0`. User copies use `ldtrb`/`sttrb`, checked as EL0 accesses whatever PAN says, with a fixup on those two instructions; PAN is turned on where present (ARMv8.1; the Pi 4's Cortex-A72 has none). Executable mappings clean and invalidate the caches through the HHDM alias. `get_random` uses `RNDR` where present (ARMv8.5; not the A72), else `MTOS_ERR_UNSUPPORTED`.

`HalPlatform` is the board around the CPU, object-safe and registered with `set_platform` (read back with `platform()`) as the CPU is: `dma_constraints()` (`max_phys`, exclusive, and `coherent`; `mtoskrnl-ke-vm`'s `alloc_dma` clamps every buffer below the platform's `max_phys`), `pci_read_cfg`/`pci_write_cfg` (width 1/2/4 at an offset below 256, all ones where no function answers, `MTOS_ERR_UNSUPPORTED` without PCI; one config access at a time under the rank-85 lock), `pci_mem_phys(a)` (where the CPU sees PCI memory address `a`: the same address on a PC and QEMU `virt`, through the device tree's outbound window on a Pi, whose BAR0 below the root port the platform assigns at boot), `power_off()` and `reboot()`. The interrupt controller and timer belong to the CPU crates, the early console to `mtoskrnl-hal`: it writes each byte to the UART, lock-free, and to the framebuffer under the rank-255 lock, taken per byte so a long write never keeps interrupts masked. The framebuffer text console (`mtoskrnl/hal/src/fb.rs`) is the kernel's own copy of `boot-vid`'s drawing, with the same font (`cargo xtask font` writes both): it keeps the text on screen (at most 240×67 cells, a 1920×1080 screen's; a larger screen uses its top-left part) and scrolls by redrawing from it, never reading framebuffer memory. It draws printable ASCII, expands tabs to 8 columns, moves back on backspace and shows each other UTF-8 character as `?`. `HalFirmware` consumes `base_bootabi::BootInfo` (**30B**).

| Platform | DMA | PCI config | Power |
| :--- | :--- | :--- | :--- |
| PC (amd64, in `mtoskrnl-hal`) | Coherent, anywhere | Ports `0xCF8`/`0xCFC` | Reboot through `0xCF9`; power off only halts (`\_S5` is AML) |
| QEMU `virt` (aarch64, in `mtoskrnl-hal`) | Coherent, anywhere | ECAM (`pci-host-ecam-generic`, first 16 buses) | PSCI from the DT |
| Raspberry Pi 4 / 400 (`mtoskrnl-hal-plat-rpi`) | Non-coherent, below the PCIe inbound window (`dma-ranges`, 3 GiB) | brcmstb: the root port at bus 0, the one device on its secondary bus through `EXT_CFG_INDEX`/`EXT_CFG_DATA`, link up only | PSCI from the DT if the firmware adds a `psci` node, else halt |

**Raspberry Pi 4 / 400 (`mtoskrnl-hal-plat-rpi`):** `probe` reads the mailbox, the VideoCore's view of RAM (`/soc` `dma-ranges`: the first GiB at `0xC0000000`), the PCIe registers and inbound window from the DT, translated through each bus's `ranges` (`mtoskrnl-hal-fw-dt`, `base_rtl::fdt::translate`), while boot memory still holds it. At `init_platform` it maps the mailbox and PCIe registers, takes a one-page property buffer the VideoCore reaches, and, the UEFI firmware having left the root complex and link up, only sends the VL805 xHCI reset notify (property tag `0x00030058`, `bus << 20`) so the VideoCore reloads the USB controller's firmware, as Linux does after link-up. The GIC-400 and generic timer are the CPU crate's. `MiniUart` drives the AUX Mini UART when `BootInfo` names it as the console, as the firmware set it up (its baud rate follows the VideoCore clock): polled on `AUX_MU_LSR` (bit 0 data ready, bit 5 transmitter empty).

### 3.2 HAL Target Profiles & `22B` ACPI Requirement

| Target Profile | `cpu/*` | `plat/*` | `fw/*` | M1 Status |
| :--- | :--- | :--- | :--- | :--- |
| QEMU/OVMF `amd64` | `mtoskrnl-hal-cpu-amd64` | `mtoskrnl-hal-plat-vm` (COM1 TX/RX) | `mtoskrnl-hal-fw-acpi` (+ MADT ISO parsing, **22B**) | **Primary bring-up & test (11A)** |
| QEMU `virt` `aarch64` | `mtoskrnl-hal-cpu-aarch64` | `mtoskrnl-hal-plat-vm` | `mtoskrnl-hal-fw-dt` (`base_rtl::fdt`, **31A**) | **CI compile-check required (11A)** |
| `amd64` PC | `mtoskrnl-hal-cpu-amd64` | `mtoskrnl-hal-plat-pc` | `mtoskrnl-hal-fw-acpi` | Post-M1 (M3) |
| Raspberry Pi 4 / 400 | `mtoskrnl-hal-cpu-aarch64` | `mtoskrnl-hal-plat-rpi` | `mtoskrnl-hal-fw-dt` | Post-M1 (M2) |

*`mtoskrnl-hal-fw-acpi` requirement (**22B**):* Parse MADT Interrupt Source Override (ISO) entries so legacy ISA IRQ 1 (PS/2 keyboard) maps to its true IOAPIC GSI and trigger/polarity flags when `sys-ps2kbd.sys` registers IRQ 1.

---

## 4. Layer 1: Memory Core & Executive Core

`mtoskrnl-ke-vm` sits directly on the HAL and comes up first; `mtoskrnl-ke-ts` builds on it and allocates freely.

### 4.1 Locks & Global Lock Ranks (`mtoskrnl-hal-core`)

* `mtoskrnl-hal-core` provides `SpinLock<T>`: acquiring raises to the lock's `Irql` through `cpu()` and, in debug builds, checks the lock's rank against the ranks this CPU already holds. Every kernel crate uses it, so the memory core needs nothing above the HAL.
* A spinlock's `Irql` is `Dispatch` or higher, so its holder is never preempted and held ranks can be tracked per CPU. The `Passive` ranks (`10`–`40`) are sleeping locks: `mtoskrnl-ke-ts` provides `Mutex<T>` (a futex on its own state word) and, in debug builds, tracks their ranks per thread.
* **Global Lock-Rank Table (acquire strictly ascending; debug assertions panic on violation):**

| Rank | Subsystem Lock | Max `Irql` | Notes |
| :--- | :--- | :--- | :--- |
| `10` | Process / `ProcessIoState` | `Passive` | Outer syscall serialization |
| `11` | `mtoskrnl-ps` thread registry, `ProcessHook` slot | `Passive` | Held across spawn, so a new thread is registered before it can trap; the two are never held together |
| `12` | `mtoskrnl-ns` `MountTable` | `Passive` | Snapshotted, never held across a message |
| `15` | Built-in server state (`mtoskrnl_msg::Served`, `\proc\` and `\vol\` fid tables) | `Passive` | May call `mtoskrnl-msg`, never process or namespace locks; `\proc\` and `\vol\` hold theirs only inside a call and read processes and mount tables without it |
| `20` | `mtoskrnl-msg` channel, fid & tag tables | `Passive` | Never held across an endpoint call |
| `30` | `mtoskrnl-drv` registry & unload drain | `Passive` | Never held while driver code runs; quiesce waits outside held lower locks |
| `40` | `mtoskrnl-mm` per-space VAD table | `Passive` | Calls down to `mtoskrnl-ke-vm` |
| `45` | `mtoskrnl-mm` ring-id and `mtos.dll` registries | `Passive` | Leaves: never held across anything |
| `46` | `mtoskrnl-ns` client -> mount table registry | `Passive` | Leaf: released before the table is locked |
| `50` | `mtoskrnl-ke-ts` scheduler runqueues & futex buckets | `Dispatch` | Short critical sections; may allocate |
| `55` | `mtoskrnl-drv` per-driver resources (pool, MMIO, DMA, in-flight tags, vtable) | `Dispatch` | Leaf; may allocate. `HostApi` may be called from a DPC |
| `60` | `mtoskrnl-ke-vm` kernel heap | `Dispatch` | Never blocks or wakes threads |
| `70` | `mtoskrnl-ke-vm` PFN database & page tables | `Dispatch` | Frame allocation/free |
| `72` | `mtoskrnl-ke-vm` RAM ranges | `Dispatch` | Leaf: the boot map's RAM, merged, for `MtMapDevice`'s check |
| `80` | `mtoskrnl-drv` IRQ slot table | `Device` | Leaf; taken in interrupt context to find a slot's isr/dpc |
| `82` | `mtoskrnl-hal-cpu-amd64` IOAPIC select/window pair | `Device` | Leaf: one redirection entry |
| `85` | HAL PCI config access (`mtoskrnl-hal-cpu-amd64` `0xCF8`/`0xCFC`, `mtoskrnl-hal-plat-rpi` brcmstb index/data) | `Device` | Leaf: one config access |
| `90` | `mtoskrnl-ke-ts` per-CPU DPC queues | `Device` | Fixed-size: ISRs queue DPCs and cannot allocate |
| `255` | `EarlyConsole` / panic log leaf lock | `High` | Leaf only — never acquires any other lock |

### 4.2 Core Memory Management (`mtoskrnl-ke-vm`)

* Maintains PFN DB (consuming `BootMemoryRegion` kinds; reclaims `BootReclaimable` after Phase 0 and `BootBundle` after Phase 1 mounts `C:\`), removes the bootloader's temporary identity trampoline page in Phase 0, and drives page tables via `mtoskrnl-hal-core`.
* Provides the kernel heap: one **non-paged** pool, usable up to `Irql::Dispatch`. Blocks up to 2 KiB come from power-of-two size-class free lists carved from whole frames; larger requests take contiguous frames. Both are used through the HHDM, so the heap needs no kernel mappings. It never blocks or calls the scheduler; when frames run out it fails with `MTOS_ERR_NO_MEM`. `mtoskrnl-ex` registers it as the `#[global_allocator]`, so every kernel crate uses `alloc` (`Box`, `Vec`, `BTreeMap`, `Arc`). A blocking **paged** pool is deferred to Phase 2 with `BackingPager` in `mtoskrnl-mm` (**4A**).
* The PFN DB is one `u32` reference count per frame of the RAM span (`0` = free), placed in the first usable region large enough; single frames are found next-fit, contiguous runs (DMA, large heap blocks) by a linear scan.
* Provides 16 KiB **kernel stacks** in the kernel-stack window (`KSTACK_BASE`, `mtoskrnl-hal-core`), each with an unmapped guard below it. Freed stacks stay mapped for reuse. An overflow surfaces as a double fault with `CR2` in a guard and panics as such.
* Provides user page tables for `mtoskrnl-mm` (`new_space`, `map_user`, `unmap_user`, `free_space`) and whole frames (`alloc_frame`, `free_frame`, `frame_ptr`).
* Allocates contiguous **DMA** buffers honoring `align`, `max_phys` (`DmaConstraints`), and cache maintenance (`clean_dcache_range` / `inv_dcache_range` for non-coherent ARM in M2, **21A**).
* **Kernel bounce buffers** for in-flight async I/O (**17A**) are ordinary non-paged heap buffers: `mtoskrnl-msg` copies `Twrite` data in at submit and keeps `Rread` data until the submitting thread drains its completion, so `MtUnmapView`/`MtProtectView` during an async read/write never causes kernel use-after-unmap.
* Handles kernel page faults; `mtoskrnl-ex` routes the HAL's page-fault trap to it directly (no hook). The boot-time virtual layout (`KERNEL_VIRT_BASE`, `HHDM_BASE`, `MMIO_BASE` with MMIO at `MMIO_BASE + phys`, `BOOT_STACK_TOP`) is shared with the bootloader and lives in `base-bootabi`; further kernel windows live in the HAL: the kernel-stack window (`KSTACK_BASE`) and below it the 512 GiB `sys-*.sys` driver window (`SYS_BASE`), both in `mtoskrnl-hal-core` and shared by both architectures at the top of `MMIO_BASE`'s range, so MMIO is limited to physical addresses below 62.5 TiB. `map_sys`/`unmap_sys` map driver pages there. `reclaim(map, kind)` frees every region of a `BootMemoryKind`: `BootReclaimable` in `init`, `BootBundle` at the end of Phase 1.

### 4.3 Scheduler, DPCs, Futexes & Async Rings (`mtoskrnl-ke-ts`)

* **Single-core M1, SMP-ready structs (5A):** Store scheduler queues inside `PerCpu` indexed by `current_cpu_id()`. Threads, `PerCpu` blocks and queues are ordinary heap objects: the heap exists before the scheduler starts.
* **Round-robin, preemptive:** one FIFO run queue per CPU plus an idle thread. The `HZ = 100` timer (amd64: x2APIC timer calibrated against PIT channel 2) preempts the running thread every tick. Timer and dispatch interrupts both sit at `Irql::Dispatch`, so the interrupt controller holds them pending while a CPU is at `Dispatch` or above; `queue_dpc` requests the dispatch interrupt, which runs DPCs once the IRQL drops.
* **Futex queues (18A):** Require 4-byte alignment (else `MTOS_ERR_INVALID_ARG`). Key by `(AddressSpaceId, va)` when `flags == MTOS_WAIT_PRIVATE`; return `MTOS_ERR_UNSUPPORTED` for `MTOS_WAIT_SHARED` in M1. Document spurious wakeups cleanly (callers loop checking `*addr == expected`).
* **Per-thread completion ring (6A / 17A):** Bounded ring per thread storing 32-byte `MtCompletion`s drained by `MtWaitMany`. Submitting `MtReadAsync`/`MtWriteAsync` **reserves a slot up front** (returning `MTOS_ERR_WOULD_BLOCK` if full) and skips currently in-flight/reserved `u16` tags to prevent wraparound collisions.

---

## 5. Layer 2: Sections, Messaging, Namespace & Processes

### 5.1 Section & View Manager (`mtoskrnl-mm`)

* Manages user VADs (sorted non-overlapping interval map) supporting:
  * **`MtReserveRange(len, align, out_base)` (13A):** Reserves contiguous page-aligned user VA range for multi-segment ELF64 DLL loading without committing pages.
  * **`MtMapView(section, offset, len, prot, desired_addr, out_addr)` (13A):** Maps at `desired_addr` (if non-null, validating it fits inside a reserved range or is unmapped) or allocates free VA space.
  * **`MtUnmapView(addr, len)` (13A):** Unmaps exact page-aligned range `[addr, addr + len)`.
  * **`MtProtectView(addr, len, prot)`:** Applies strict $\text{W} \oplus \text{X}$ / `PT_GNU_RELRO` flips.
  * **`MtMapRing(section_id, flags, out_addr, out_len)` (14A):** Resolves opaque `section_id` from `Tring`/`Rring` and maps the shared `base-ring` section into the caller.
* **M1 file-backed sections (13A / 4A):** `MtCreateSection(size, prot, backing_fid, out_section)` derives file length via `Tstat` if `size == 0` (anonymous `size == 0` returns `MTOS_ERR_INVALID_ARG`), then **eagerly `Tread`s** file bytes into the section through `BackingPager` (`read(offset, buf) -> n`, `0` = EOF), the same trait Phase 2 will page in through.
* **Eager frames, copy on writable map:** a section owns all its frames from creation (anonymous: zeroed). Read-only and executable views share them; a writable view of a file section (at `MtMapView`, or `MtProtectView` adding `W`) gets a private copy of its pages, so M1 has no user page faults to handle.
* **Protection (`prot`):** `MTOS_PROT_READ = 1`, `MTOS_PROT_WRITE = 2`, `MTOS_PROT_EXEC = 4`; `READ` is required and `WRITE | EXEC` is rejected ($\text{W} \oplus \text{X}$). A writable view needs a section created with `WRITE`.
* **User layout:** views and reservations go first-fit in `[USER_BASE = 64 KiB, USER_VA_END - 4 KiB)`. An `AddressSpace` frees its page tables when its last reference drops; `mtoskrnl-ps` has every exiting thread switch to the kernel root (`leave_user_space`) first.
* **Images:** `map_image` lays out a validated image (`Image`: file section + `PT_LOAD` list) in one `MtReserveRange`-style reservation, zero-filling `.bss` (non-writable segments with `memsz > filesz` are rejected).
* **Ring 3 driver memory (32A):** a section is `Ram` (its own frames), `Device` (a device's registers: frames not owned, mapped uncached, nothing freed) or `Dma` (one contiguous run from `mtoskrnl-ke-vm`'s `alloc_dma`, zeroed and cleaned at once, freed whole). `map_device(pa, len)` and `alloc_dma(len, max_phys)` make one and map it read-write like any view, so `MtUnmapView` and process exit tear them down; `sync_dma(addr, len, to_device)` checks the range is the caller's DMA views and syncs it through the HHDM alias. `mtoskrnl-ex` checks `MTOS_CAP_HW_ACCESS` and refuses `MtMapDevice` over RAM: `mtoskrnl-ke-vm` keeps the boot map's non-`Reserved` regions, merged (`is_ram`), as the map itself is reclaimed.
* Caches the `C:\MTOS\Library\mtos.dll` image (`set_mtdll`/`mtdll`) mapped into every new process, and registers ring sections under opaque ids for `MtMapRing` (`register_ring`).

### 5.2 Message Routing (`mtoskrnl-msg`, `#![forbid(unsafe_code)]`)

* Automatically performs `Tversion`/`Rversion` negotiation on channel attach (`DEFAULT_MSIZE = 65_536`, `MAX_MSIZE = 1_048_576`).
* **Channels & endpoints:** A channel carries encoded `base-proto` messages to an `Endpoint` (`request(chan, ctx, bytes) -> Option<reply>`): a built-in server (wrapped by `Served`, which decodes and calls its `Server` impl through `base_proto::serve`, the one dispatcher `sdk-kdrv` and `sdk-udrv` use too), a `sys-*.sys` driver or a Ring 3 pipe. An endpoint answers at once or later through `mtoskrnl_msg::reply`; a synchronous caller blocks in `mtoskrnl-ke-ts` until its reply lands in the channel's in-flight table.
* **Multi-client fids & tags (20A):** User processes never name server fids: `mtoskrnl-msg` allocates channel-unique `server_fid: u32`s and records each one's owning `ClientId` (mount roots belong to `KERNEL`, `ClientId(0)`); `mtoskrnl-ns` maps each `MtFid` to `(channel, server_fid)`. Tags are channel-unique `server_tag: u16`s (up to 65,534 in flight per channel); an async request's client tag is its completion-ring slot tag, mapped `(client, client_tag)` -> `server_tag` for `MtFlush`. Every request carries `ReqCtx { client, tag: server_tag }`.
* **Async completion (17A):** On reply, an async request becomes a `MtCompletion` (`op` = `MTOS_OP_READ`/`MTOS_OP_WRITE`) in the submitting thread's ring; `Rread` data waits in a bounce buffer (`take_bounce`) together with the user destination address.
* **Ordered `Tflush` (20A):** Guarantees the in-flight request `old_tag` settles (normal reply or `Rerror(MTOS_ERR_CANCELLED)`) *before* `Rflush` completes.
* **Blocking servers:** `Served` parks a request its server answers with `MTOS_ERR_WOULD_BLOCK` and serves it again after every later request and every `Served::with` (how `\dev\` input arrives), answering it through `reply` once it no longer blocks. A `Tflush` of a parked request answers it `Rerror(MTOS_ERR_CANCELLED)` before the `Rflush`.
* **Ring 0 vs Ring 3 targets:** Direct dispatch for Ring 0 built-in servers / `sys-*.sys`; for Ring 3 `udrv-*.exe` servers published via `MtPostSrv` (**15A**), the posted pipe end is the endpoint: requests are queued into the pipe and the server's replies, written at its end, are split into messages and delivered through `reply`.
* Enforces configurable bounds on `msize`, per-channel queues, and active tags to prevent trivial memory exhaustion.

### 5.3 Namespace Manager (`mtoskrnl-ns`, `#![forbid(unsafe_code)]`, Decision **19A**)

Separates shareable `MountTable` from per-process `ProcessIoState`:

```rust
pub const SEP: char = '\\';

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RootPrefix {
    /// Virtual OS tree rooted at `\` (e.g., `\proc\`, `\dev\`, `\srv\`, `\pipe\`, `\net\`)
    System,
    /// Drive-letter root, normalized to ASCII uppercase (b'A'..=b'Z')
    Drive(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountKey {
    pub root: RootPrefix,
    /// ASCII-lowercased segments used SOLELY for mount-prefix matching (Decision 2A).
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdPath {
    pub root: RootPrefix,
    /// Original-case segments preserved for case-sensitive servers below mount point (19A).
    pub segments: Vec<String>,
}

pub struct MountTarget {
    pub server: ChannelId,
    pub root_fid: u32,       // Server-side fid from Tattach / Twalk(nwname = 0)
    pub root_qid: Qid,
    pub attach_args: Vec<u8>,
    pub creatable: bool,     // Set via MTOS_BIND_CREATE (MCREATE union-dir rule)
}

/// Shareable across processes via Arc<Mutex<MountTable>> (MTOS_NS_SHARE).
/// Cloned deeply (cloning each target's root_fid via Twalk(nwname = 0)) on MTOS_NS_COPY.
pub struct MountTable {
    pub mounts: BTreeMap<MountKey, Vec<MountTarget>>,
}

/// Strictly per-process (never shared, even under MTOS_NS_SHARE).
pub struct ProcessIoState {
    pub cwd: CwdPath,                          // Default C:\ after boot, \dev\ pre-mount
    pub drive_cwds: [Option<Vec<String>>; 26], // Original-case per-drive relative dirs
    pub fids: FidTable,                        // MtFid -> (channel, server fid, qid, iounit); lowest free first, at most 4096
}
```

#### Exact 5-Step Path Resolution Algorithm

1. **Validate & extract root prefix:**
   * Reject any path containing `\0` **or `/`** with `MTOS_ERR_INVALID_ARG`.
   * `^[A-Za-z]:\\`: `root = Drive(b.to_ascii_uppercase())`, remainder = `&s[3..]`.
   * `^[A-Za-z]:`: `root = Drive(b.to_ascii_uppercase())`, seed segments from `io.drive_cwds[idx]` (original case), remainder = `&s[2..]`.
   * Leading `\`: `root = System`, remainder = `&s[1..]`.
   * Otherwise: seed `root` and original-case `segments` from `io.cwd`, remainder = `s`.
2. **Record trailing separator:** `expect_dir = s.ends_with('\\')`. On open, reject with `MTOS_ERR_NOT_DIR` if `expect_dir && (qid.kind & QID_DIR == 0)`.
3. **Lexical normalization (before mount lookup):**
   * Split remainder on `\` (**never** treat `\` as an escape).
   * Skip empty segments (collapses `\\`) and `"."`. On `".."`, pop one segment if non-empty (clamped at root).
   * Keep original case in `orig_segments` for `Twalk`; compute ASCII-lowercased `key_segments` solely for `MountTable` lookup (**2A**).
4. **Longest-prefix match in `MountTable`:** Probe `(root, key_segments[..len])` down to `(root, &[])`. If absent, return `MTOS_ERR_NOT_FOUND`. `remainder = &orig_segments[matched_len..]`.
5. **Dispatch `Twalk`:** Iterate `Vec<MountTarget>` (`Before` -> existing -> `After`). Send `Twalk { fid: target.root_fid, new_fid, wnames: remainder }`. Return first complete match (`nwqid == remainder.len()`); if all fail, return last non-`NOT_FOUND` error (else `MTOS_ERR_NOT_FOUND`).

*Additional `mtoskrnl-ns` rules:*
* **`MtCreate`:** Clones `dir_fid` via `Twalk(nwname = 0)` *before* issuing `Tcreate` so caller's `dir_fid` stays intact (**19A**). In union directories, creates inside the first `MountTarget` with `creatable == true` (`MTOS_BIND_CREATE`), else returns `MTOS_ERR_ACCESS`.
* **`MtBind`:** Snapshot bind at bind time (clones `root_fid` via `Twalk(nwname = 0)`), not a dynamic symlink.
* **`MtMount`:** Duplicates the server channel reference and leaves `server_fid` open for caller to clunk. `mtoskrnl-ns` mounts a `ChannelId` (attaching as `KERNEL`); turning a `MtFid` on `\srv\<name>` into its channel arrives with `mtoskrnl-sv-srv`.
* **`Tremove`:** Always removes `fid` from `ProcessIoState::fids` even if the server returns an error.

#### Canonical Initial Namespace (after Phase 1 Boot)

| Path | Backing Server | Purpose |
| :--- | :--- | :--- |
| `\proc\` | `mtoskrnl-sv-proc` (Ring 0) | Process/thread status, memory stats, control files |
| `\env\` | `mtoskrnl-sv-env` (Ring 0) | Per-process/inherited environment files (keyed via `ReqCtx::client`) |
| `\srv\` | `mtoskrnl-sv-srv` (Ring 0) | Published IPC endpoints (`blk0`, `fat0`, `kbd0`, `udrv-*` pipes); mounted in every `MTOS_NS_CLEAN` namespace |
| `\vol\` | `mtoskrnl-sv-vol` (Ring 0) | Lists mounted `A:`–`Z:` roots for `ReqCtx::client`'s `MountTable` |
| `\pipe\` | `mtoskrnl-sv-pipe` (Ring 0) | Full-duplex anonymous & named pipes |
| `\net\` | `mtoskrnl-sv-net` (Ring 0) | Plan 9 TCP/IP tree (Option Y: `smoltcp`; loopback/stub in M1, **24A**) |
| `\dev\` | `mtoskrnl-sv-dev` (Ring 0) | `null`, `zero`, `cons` (TX + cooked COM1/`kbd<n>` RX, **22B**), `kdrv\ctl`, `kdrv\<name>.<id>\stats` (`mtoskrnl-drv`), `dt\<device>\{compatible,reg,interrupts}` (`mtoskrnl-sv-dt`) |
| `\lib\` | Union bound to `C:\ProgramData\Library\` -> `C:\MTOS\Library\` | System shared DLL search tree (**27A**) |
| `C:\` | `sys-fat.sys` (Ring 0 M1) | Shared GPT FAT32 boot & system volume (**23B**) |

### 5.4 Process & Thread Manager (`mtoskrnl-ps`, `#![forbid(unsafe_code)]`)

`MtCreateProcess(exe_fid, startup, ns_flags, cap_mask, out_proc)`:
1. Verify caller holds `MTOS_CAP_SPAWN` (**16A**). Compute child `effective_caps = parent.cap_mask & cap_mask`.
2. Verify `exe_fid` is open **read-only** (else `MTOS_ERR_ACCESS`); validate ELF64 **`MT_KIND_EXE`** (**25A** — reject `MT_KIND_KRNL`/`DLL`/`SYS`) via `base_rtl::elf64`. `exe_fid` is borrowed.
3. Build child `MountTable` (`MTOS_NS_SHARE` = share `Arc`, `MTOS_NS_COPY` = clone + `Twalk(0)` `root_fid`s, `MTOS_NS_CLEAN` = only `\srv` mounted, as Plan 9's `#s` stays reachable, from the channel `mtoskrnl-ex` hands `mtoskrnl_ns::set_srv`) and fresh `ProcessIoState` (**19A**).
4. Map `exe_fid` image, cached `mtos.dll` section, initial user stack, and **deep-copied/rebased `MtStartupInfo`** (copying `argv` array, `argv[i]` strings, `cwd`, and `effective_caps` into child address space; mapping caller's valid `stdin_fid`/`stdout_fid`/`stderr_fid` into child `FidTable` slots even under `MTOS_NS_CLEAN`).
5. Create thread 0 at `mtos.dll`'s ELF `e_entry`, which is `LdrInitializeThunk` (so the kernel needs no symbol lookup), with `rdi`/`x0` = `&child_startup_info` and `rsi`/`x1` = where the exe's vaddr 0 is mapped (`mtos.dll` finds its own base PC-relatively). Entry state is as if called: `rsp + 8` is 16-byte aligned.
* **User stacks & TLS:** the kernel allocates every user stack as its own section and view with an unmapped guard page below (thread 0: 1 MiB; `MtCreateThread`: `stack_size` rounded up, `0` = 1 MiB, at most 256 MiB). `mtdll-rt` puts the TLS block at the top of that stack, so unmapping the stack frees both.
* **`MtExitThread` teardown:** Thread traps into kernel; kernel switches off the thread's user space, unmaps its stack (and so its TLS block), records exit status (waking `MtWaitThread`). The last thread out closes the namespace, drops the handles and the address space, and wakes `MtWaitProcess`.
* **`MtExitProcess`:** records the exit code and kills every other thread (`mtoskrnl-ke-ts` `kill`: its wait ends with `MTOS_ERR_CANCELLED`); a killed thread exits at its next kernel boundary (syscall return or interrupt from Ring 3), never mid-kernel. A synchronous message call is not interrupted. A fault in Ring 3 exits the process with code `-1`.
* **The kernel as parent:** `kernel_process(ns)` is pid 0 (`ClientId(0)`, `MTOS_CAP_ALL`, no threads), the parent `mtoskrnl-ex` spawns `sm.exe` from.
* **`ProcessHook`:** called outside any lock just before a child's first thread starts (`spawned(parent, child)`) and after its last thread exits (`exited(client)`). `mtoskrnl-ex` wires it to `\env\`.
* **`kill(p, code)`** ends a process from outside (`\proc\<pid>\ctl`); each thread exits at its next kernel boundary, as with `MtExitProcess`. A process is named by its `argv[0]` and records its parent's pid.
* **Syscall decoding** lives in `mtoskrnl-ex` (`syscall.rs`, the `SyscallHandler`): it copies user arguments in and results out through the HAL and calls `mtoskrnl-ns`, `mtoskrnl-mm`, `mtoskrnl-ps` and `mtoskrnl-ke-ts`. `ReqCtx::client` for a process is `ClientId(pid)`; its futexes are keyed by `(pid, va)`.

---

## 6. Layer 3: Built-In Kernel Servers (`mtoskrnl/sv/*`)

All `mtoskrnl-sv-*` crates are **`#![forbid(unsafe_code)]`** with zero cross-dependencies between siblings.

* **`mtoskrnl-sv-srv` (`\srv\`):** Maps names to `ChannelId`s (kernel `sys-*.sys` endpoints or Ring 3 `MtPipe` endpoints posted via `MtPostSrv`, **15A**). A fid on a name is what `MtMount` takes (`MTOS_CAP_MOUNT`); `Tremove` delists it. Implements `EndpointPublisher` once `mtoskrnl-drv` defines it.
* **`mtoskrnl-sv-proc` (`\proc\`):** A directory per live process: `<pid>\status` (`<pid> <ppid> <name> <running|exiting> <threads>`), `<pid>\mem` (`<bytes of address space claimed> <bytes of it mapped>`), `<pid>\ctl` (takes `kill`; `suspend` is `MTOS_ERR_UNSUPPORTED` in M1).
* **`mtoskrnl-sv-env` (`\env\`):** Variables as files, a set per `ReqCtx::client` (**20A**), names case-sensitive, at most 64 KiB each. A child starts with a copy of its parent's set (`ProcessHook`).
* **`mtoskrnl-sv-vol` (`\vol\`):** An empty file per drive letter in `ReqCtx::client`'s `MountTable` (**20A**), found through the `mtoskrnl-ns` client registry.
* **`mtoskrnl-sv-dev` (`\dev\`):** `null`, `zero`, `cons`. `cons` writes go to the `EarlyConsole` (the UART and the framebuffer); reads are cooked: typed bytes are echoed, backspace edits, a read returns at most one line, `^D` on an empty line is end of file. Bytes arrive through `mtoskrnl_sv_dev::input`, fed by a `mtoskrnl-ex` thread polling the console UART every tick (no IRQ routed for it) and by a `mtoskrnl-ex` thread per keyboard, started when a `kbd<n>` is published by a driver (`EndpointPublisher`) or posted by a Ring 3 server (`MtPostSrv`): it reads its `data` until the read fails (**22B**). `\dev\kdrv\` is not part of it: `mtoskrnl-drv` serves that tree itself and `mtoskrnl-ex` mounts it at `\dev\kdrv` (longest prefix wins).
* **`mtoskrnl-sv-dt` (`\dev\dt\`):** The device tree's enabled devices, read-only, from `mtoskrnl-hal`'s `dt_devices()` (empty on amd64), which `mtoskrnl-ex` hands it once in Phase 1 (`set`) and mounts at `\dev\dt` like `\dev\kdrv`. One directory per device, named by its path without the leading `/` and with `/` as `.` (`soc.serial@7e215040`; a repeated name keeps the first), holding `compatible` (one string per line, most specific first), `reg` (`<addr> <len>` lines in hex, CPU physical, only windows that reach the CPU's address space), `interrupts` (`<intid> <trigger>` lines: the GIC INTID `route_irq` takes, then `edge-rising`, `edge-falling`, `level-high` or `level-low`) and `mac` (the node's `local-mac-address`, which the Pi firmware fills in, as 12 hex digits; empty without one). Drivers find their device by its `compatible`; the DT is parsed nowhere but `mtoskrnl-hal-fw-dt`.
* **`mtoskrnl-sv-pipe` (`\pipe\`):** Full-duplex stream pipes, 64 KiB buffered per direction. Tree: `\pipe\new` (clone file: opening it makes a pipe, reading it gives the id) and `\pipe\<id>\{a,b}`. `MtPipe` attaches with `"new"` and opens both ends directly (works under `MTOS_NS_CLEAN` and backs **15A** `MtPostSrv`). EOF once the peer end has no open fid (or is shut for writing) and is drained; `MTOS_ERR_BROKEN_PIPE` on write to a closed peer. `MTOS_PIPE_MSG`, `\pipe\<id>\ctl` and `\pipe\named\` are deferred.
* **`mtoskrnl-sv-net` (`\net\`, Option Y / **24A**):**
  * Tree: `\net\arp` (empty), `\net\iproute` (`<net>/<prefix> <ifc>` and `0.0.0.0/0 <ifc> <gateway>` lines), `\net\ipifc` (reads `<n> <ifc> <ip>/<prefix> mtu <mtu>` per interface, `0 lo` first; takes `add <ifc> <ip>/<prefix> [<gateway>]`, kept by name and applied when that NIC attaches, so `sm.exe` may write it first), `\net\cs` (write `tcp!127.0.0.1!80`, read `\net\tcp\clone 127.0.0.1!80`; numeric only, `*` for announce), and `\net\{tcp,udp}\clone` + `<n>\{ctl,data,listen,local,remote,status}`.
  * Plan 9 conversations: opening `clone` makes one, at its `ctl` (reading it gives `n`); `ctl` takes `connect a!p`, `announce *!p` and (tcp) `hangup`. An announced tcp conversation keeps up to 8 accepted connections; opening its `listen` waits for one and gives the new conversation's `ctl`. A conversation lives while a fid is on it; then tcp closes gracefully in the background (reset after 10 s). An announced udp conversation only receives; writing needs `connect` (Plan 9 `headers` mode deferred).
  * Internal `NetEngine` trait (`engine.rs`), implemented by `SmoltcpEngine`: smoltcp 0.14 (`default-features = false`; `alloc`, `medium-ethernet`, `medium-ip`, `proto-ipv4`, `socket-tcp`, `socket-udp`). Net 0 is a `127.0.0.1/8` loopback interface; each NIC attached adds an Ethernet one, each net with its own smoltcp `Interface` and socket set. A conversation's socket lives on one net: opened on net 0, it moves at `connect` to the net its destination is reached by (`127/8` loopback, else the net whose link holds it, else one with a gateway); an announced one has a listener (or bound udp socket) on every net, NICs attached later included. An Ethernet net's device is two frame queues of 64: `input` fills one, `output` empties the other, frames padded to 60 bytes. Polled at every request, every frame in and by `tick()`, which the `mtoskrnl-ex` poller thread calls every 10 ms; time comes from `mtoskrnl_ke_ts::now`. IPv6/DHCP/DNS deferred.
  * NICs: a driver serves `\srv\ether<n>` (`sdk_udrv::ether` for Ring 3 ones): `data`, one frame per read or write (a read with no frame within a few ms is `MTOS_ERR_TIMEOUT`), and `addr`, the MAC in hex. When one is published or posted, `mtoskrnl-ex` starts a pump thread: it reads `addr`, calls `mtoskrnl_sv_net::attach(name, mac)` for a net, then loops reading a frame into `input` and writing what `output` has, until a read fails otherwise than by timing out; a frame the NIC fails to send is dropped.
  * `xtask` pins the crates.io crates it builds (`xtask/src/audit.rs`): `check-deps` fails on any crate or version outside the table, `check-safety` reports each crate's `unsafe` count and fails when one changes.

---

## 7. Dynamic Kernel Drivers (`mtoskrnl/drv` & `base/kabi`)

### 7.1 Stable C ABI (`base/kabi`, `KDRV_ABI_VERSION = 1`, Decisions **21A** & **22B**)

All status returns use `MtStatus` (`u32`, `0 = MTOS_OK`).

**IRQL / Concurrency Contract:**
* `DriverVtable::{on_msg, on_flush, on_reply, on_unload, on_wake}` run at **`Irql::Passive`** (may sleep and allocate pageable pool).
* Registered `isr` runs at **`Irql::Device`** (non-blocking, non-pageable pool only).
* Registered `dpc` runs at **`Irql::Dispatch`** (non-blocking, non-pageable pool only).
* `HostApi::wake` is safe from `Passive` or `Dispatch`; `reply_msg` from `Passive` only (a DPC wakes the driver, whose `on_wake` replies).

```rust
pub const KDRV_ABI_VERSION: u32 = 1;

#[repr(C)]
pub struct ByteSlice { pub ptr: *const u8, pub len: usize }

#[repr(C)]
pub struct PciAddr { pub seg: u16, pub bus: u8, pub dev: u8, pub func: u8 }

#[repr(C)]
pub struct HostApi {
    pub abi_version: u32,
    pub driver_id: u32,
    pub host_ctx: *mut core::ffi::c_void,

    /* Pool, MMIO & DMA (21A) */
    pub alloc: extern "C" fn(ctx: *mut core::ffi::c_void, size: usize, align: usize, non_paged: bool) -> *mut u8, // non_paged ignored in M1: all pool is non-paged
    pub dealloc: extern "C" fn(ctx: *mut core::ffi::c_void, ptr: *mut u8, size: usize, align: usize),
    pub map_mmio: extern "C" fn(ctx: *mut core::ffi::c_void, phys: u64, len: usize, out_va: *mut *mut u8) -> u32,
    pub unmap_mmio: extern "C" fn(ctx: *mut core::ffi::c_void, va: *mut u8, len: usize) -> u32,
    pub alloc_dma: extern "C" fn(
        ctx: *mut core::ffi::c_void, len: usize, align: usize, max_phys: u64,
        out_phys: *mut u64, out_va: *mut *mut u8,
    ) -> u32,
    pub dealloc_dma: extern "C" fn(ctx: *mut core::ffi::c_void, phys: u64, va: *mut u8, len: usize) -> u32,
    pub dma_sync: extern "C" fn(ctx: *mut core::ffi::c_void, va: *mut u8, len: usize, to_device: bool) -> u32,

    /* Scoped x86 Port I/O (amd64 only; returns MTOS_ERR_UNSUPPORTED on aarch64) (22B) */
    pub port_read_u8: extern "C" fn(ctx: *mut core::ffi::c_void, port: u16, out_val: *mut u8) -> u32,
    pub port_write_u8: extern "C" fn(ctx: *mut core::ffi::c_void, port: u16, val: u8) -> u32,

    /* PCI Discovery & Config Space (21A) */
    pub pci_find: extern "C" fn(
        ctx: *mut core::ffi::c_void, class_code: u32, class_mask: u32,
        index: u32, out_addr: *mut PciAddr,
    ) -> u32,
    pub pci_read_cfg: extern "C" fn(ctx: *mut core::ffi::c_void, addr: PciAddr, offset: u16, width: u8, out_val: *mut u32) -> u32,
    pub pci_write_cfg: extern "C" fn(ctx: *mut core::ffi::c_void, addr: PciAddr, offset: u16, width: u8, val: u32) -> u32,

    /* IRQs */
    pub register_irq: extern "C" fn(
        ctx: *mut core::ffi::c_void, irq: u32,
        isr: extern "C" fn(drv_ctx: *mut core::ffi::c_void) -> bool,
        dpc: extern "C" fn(drv_ctx: *mut core::ffi::c_void),
        drv_ctx: *mut core::ffi::c_void,
    ) -> u32,

    /* Server & Client Channel IPC (e.g., sys-fat -> \srv\blk0) (21A) */
    pub publish_endpoint: extern "C" fn(ctx: *mut core::ffi::c_void, name: ByteSlice, out_chan: *mut u64) -> u32,
    pub reply_msg: extern "C" fn(ctx: *mut core::ffi::c_void, chan: u64, tag: u16, msg: ByteSlice) -> u32,
    pub open_channel: extern "C" fn(ctx: *mut core::ffi::c_void, srv_name: ByteSlice, out_chan: *mut u64) -> u32,
    pub send_msg: extern "C" fn(ctx: *mut core::ffi::c_void, chan: u64, tag: u16, msg: ByteSlice) -> u32,

    /* Time, Scheduling & Diagnostics (21A) */
    pub query_time: extern "C" fn(ctx: *mut core::ffi::c_void, out_mono_ns: *mut u64, out_unix_ns: *mut u64) -> u32,
    pub sleep_ms: extern "C" fn(ctx: *mut core::ffi::c_void, ms: u32),
    pub yield_thread: extern "C" fn(ctx: *mut core::ffi::c_void),
    pub log: extern "C" fn(ctx: *mut core::ffi::c_void, level: u8, text: ByteSlice),
    /// From Passive or Dispatch: the kernel calls on_wake soon, at Passive, on its worker thread.
    pub wake: extern "C" fn(ctx: *mut core::ffi::c_void),
    /// Memory BAR bar (0-5) of addr as a CPU physical address, for map_mmio.
    pub pci_bar: extern "C" fn(ctx: *mut core::ffi::c_void, addr: PciAddr, bar: u8, out_phys: *mut u64) -> u32,
}

#[repr(C)]
pub struct DriverVtable {
    pub abi_version: u32,
    pub drv_ctx: *mut core::ffi::c_void,
    pub on_msg: extern "C" fn(drv_ctx: *mut core::ffi::c_void, client: u64, chan: u64, tag: u16, req: ByteSlice),
    pub on_flush: extern "C" fn(drv_ctx: *mut core::ffi::c_void, chan: u64, old_tag: u16),
    pub on_reply: extern "C" fn(drv_ctx: *mut core::ffi::c_void, chan: u64, tag: u16, resp: ByteSlice),
    pub on_unload: extern "C" fn(drv_ctx: *mut core::ffi::c_void) -> u32,
    pub on_wake: extern "C" fn(drv_ctx: *mut core::ffi::c_void),
}

pub type DriverEntryFn = extern "C" fn(
    host: *const HostApi,
    cfg: ByteSlice,
    out_vtable: *mut DriverVtable,
) -> u32;
```

*Note:* `port_read_u8`/`port_write_u8` validate the port against the driver's allowlist, given to `MtLoadDriver` (e.g., `0x60`/`0x64` for `sys-ps2kbd.sys`, from `ports` in `drivers.toml`). `sdk-kdrv` wraps this raw ABI into `export_kdrv!(MyDriver);` bridging `base-proto` against the `Server` trait with `ReqCtx`.

*`sdk-kdrv`:* a driver implements `base_proto::Server` and `sdk_kdrv::Driver` (`const NAME` for the note, `init(host, cfg)` which publishes its endpoints, optional `unload`). `export_kdrv!` generates the note parts, `mt_driver_entry`, the vtable, a `#[global_allocator]` on the `HostApi` pool and a `#[panic_handler]` that logs `panic: <msg>` and yields forever. One lock (spinning with `yield_thread`) serializes the driver; each request is decoded and served in `on_msg`. A request the driver answers `MTOS_ERR_WOULD_BLOCK` is parked, as `mtoskrnl_msg::Served` does, and served again after every later request and every `on_wake`; `on_flush` answers a parked request `Rerror(MTOS_ERR_CANCELLED)`. `Host` wraps every `HostApi` call; `Host::register_irq(irq, isr: fn() -> bool)` runs `isr` at `Device` (lock-free state only) and, when it returns true, a DPC that calls `wake`, so parked requests are retried at `Passive`. `sdk_kdrv::host()` gives the `Host` to code that has none at hand, such as an isr. `Host::call(chan, &Msg)` is the client side: it picks a free tag, sends, and yields until `on_reply` (which takes only a small pending-reply table, never the driver lock, since a reply can arrive inside `send_msg`) delivers that tag's reply; an `Rerror` comes back as its status. A driver's replies are held until its entry returns, so `init` must not call: `sys-fat.sys` opens its volume at the first `Tattach`.

*M1 implementation (`mtoskrnl-drv`):*
* Driver code runs on the calling thread at `Passive` and may be entered by several threads at once: `on_msg` on the requester's, `on_reply` on the replier's. A driver's endpoint answers `Tversion` itself (`publish_endpoint` runs inside `mt_driver_entry`); requests before the entry returns get `MTOS_ERR_BUSY`. A `Tflush` calls `on_flush`; if the old request is still unanswered it is cancelled before the `Rflush` (**20A**).
* `reply_msg` only answers on the driver's own channels, and from `Passive` only (else `MTOS_ERR_UNSUPPORTED`): a DPC calls `wake`, and `mtoskrnl-drv`'s worker thread then calls the driver's `on_wake` at `Passive`.
* `register_irq` takes ISA IRQs 0–15 (M1), one driver per IRQ, at `Passive`. `mtoskrnl-drv` gives each one of 16 device slots and has `IrqRouter` route it (`mtoskrnl-ex`: MADT override → IOAPIC entry → vector `0x30 + slot` on the boot CPU, class 3, so masked at `Device` but not at `Dispatch`). On the interrupt the HAL's handler calls `mtoskrnl_drv::interrupt(slot)`, which raises to `Device`, runs `isr`, and queues the `dpc` if it returns true; both enter the driver like any other call, so unload's dead-and-drained wait covers them.
* A driver is a client as `ClientId(1 << 63 | id)`. `send_msg` takes whole messages with the driver's own fids and tags; `mtoskrnl-msg` maps them to channel-unique ones and the reply comes back to `on_reply` with the driver's tag. Replies that arrive while the entry still runs are held until it returns.
* `pci_*` go through the platform's config access (`HalPlatform`; segment 0 only, offsets below 256; any function, as Ring 0 drivers are trusted); `pci_find` scans every bus, device and function per call and returns the `index`'th whose class code matches under `class_mask`. On QEMU `virt` they go through the DT's `pci-host-ecam-generic` ECAM window, whose first 16 buses `init_platform` maps (the firmware has enumerated the bus and assigned BARs; later buses read as absent); a Raspberry Pi has the root port and the device below it. `query_time` gives unix time `0` (no wall clock yet).
* `\dev\kdrv\ctl` reads one `<id> <name> <state>` line per driver and takes `unload <id>` or `unload <id> force`; `\dev\kdrv\<name>.<id>\stats` reads `<id> <state> <inflight> <fids> <pool> <mmio> <dma>` (bytes). States: `loading`, `running`, `unloading`, `dead`, `leaked`.

### 7.2 `.sys` MVP Verification Checklist (9C) & M1 Driver Notes

`mtoskrnl-drv` checks: (1) `base_rtl::elf64` passes with `MT_KIND_SYS` and matching `e_machine`; (2) `kdrv_abi_version == 1`; (3) zero `DT_NEEDED`, no `PT_TLS`, no `DT_INIT_ARRAY`, `DT_RELA` `RELATIVE` only (`-z defs`); (4) packed LE `entry_offset` inside `RX` `PT_LOAD`; (5) strict $\text{W} \oplus \text{X}$, guard pages, and `flush_icache_range` before calling `entry_offset`. No `PT_INTERP`; relocations may only target writable segments. The image is built in fresh frames through the HHDM (copied, `.bss` zeroed, relocated) before any page is mapped, so no page is ever writable and executable. A driver may be loaded more than once (each load its own image, globals and id), so `\dev\kdrv\` names its directories `<name>.<id>`.

`tgt/sys.ld` emits `entry_offset`: the driver supplies the note in two byte arrays, `.mtdrv.head` (note header, name, `kdrv_abi_version`) and `.mtdrv.tail` (`flags`, `name_len`, name), and the script places `QUAD(mt_driver_entry)` between them (`export_kdrv!` generates both).

**M1 Out-of-Tree Ring 0 Drivers:**
* **`sys-virtio-blk.sys` (31A):** Abstracts over both VirtIO-PCI (`amd64` QEMU) and VirtIO-MMIO (`aarch64` QEMU `virt`). Publishes `\srv\blk0`. Receives `cfg` (e.g., `transport=auto`) from Phase 1 boot bundle. M1: the first virtio-blk on PCI (class `01:00`, vendor `0x1AF4`, device `0x1001`/`0x1042`), virtio 1.x modern transport, one 8-entry split virtqueue, polled (no IRQs), one request at a time through a 64 KiB DMA bounce buffer, 5 s timeout. `cfg` is `transport=auto` or `transport=pci`; the MMIO transport and its discovery come with the aarch64 kernel (M2). `\srv\blk0` is a root holding `data`, the whole disk (stat size = capacity; read-only if the device says so), and `bsize`, the block size as text (`512\n`): reads and writes start on a 512-byte sector, a read's count is cut to whole sectors, a write's must be whole. Unload resets the device before freeing its DMA.
* **`sys-fat.sys` (23B):** Talks to `\srv\blk0` via `open_channel`/`send_msg`. Includes a minimal `#![forbid(unsafe_code)]` MBR/GPT parser selecting the shared FAT32 ESP/`C:\` partition (or `part=<n>` from `cfg`/`attach_args`). Rejects reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, with/without extension) and trailing dots/spaces (`MTOS_ERR_INVALID_ARG`). Uses `query_time` for `mtime_ns`. `cfg` is `blk=<srv>;srv=<name>;part=auto|<n>` (defaults `blk0`, `fat0`, `auto`); `init` only opens the blk channel and publishes, the volume (the blk server's `bsize` must read `512`, else `MTOS_ERR_UNSUPPORTED`; GPT, else MBR, else a bare file system; `part=auto` takes the first partition with a FAT32 boot sector, 512-byte sectors only) is opened at the first `Tattach`. Read, create (files and directories), write/extend, `OTRUNC`, `OAPPEND`, remove (empty directories only, else `MTOS_ERR_BUSY`); `wstat` is `MTOS_ERR_UNSUPPORTED` (no rename). Names match ignoring ASCII case; long names are read and written (VFAT LFN with a `BASE~N.EXT` alias; names that are exact upper-case 8.3 get no long name). Both FAT copies are written; FSInfo's free count is set to unknown on the first change. No caching beyond one FAT sector; each fid re-reads its directory entry. Qid paths are the 8.3 entry's disk position.
* **`sys-test.sys`:** test only, built on `sdk-kdrv`: publishes `\srv\test` (one file, `hello`); `test-qemu` loads it from `boot.bnd` (not boot-critical), reads it, and unloads it.
* **`sys-ps2kbd.sys` (22B — `amd64` only, `boot = false`):** Loaded by `sm.exe` from `\drv\sys-ps2kbd.sys`. Uses scoped `port_read_u8`/`port_write_u8` (`0x60`/`0x64`) and `register_irq(1, ...)` (routed via MADT ISO in `mtoskrnl-hal-fw-acpi`). Translates Set 1 scancodes (Shift/Ctrl/Alt/Enter/Backspace) to UTF-8 in a bounded ring buffer and publishes `\srv\kbd0` (fed into `\dev\cons` through `mtoskrnl_sv_dev::input`). Fails probe gracefully if no i8042 exists. M1: turns on the controller's IRQ 1 and translation and has the keyboard scan; the isr reads one byte into a 256-byte lock-free ring; reads translate it (US layout, Shift, Caps Lock, Ctrl+letter as control codes, Enter as CR; extended `E0` keys have no text) and park while there is no text. `\srv\kbd0` is a root holding `data`, read-only. `test-qemu` loads it from `boot.bnd` (non-critical) and types into it through QEMU's monitor; the image also carries it as `C:\MTOS\Drivers\sys-ps2kbd.sys`.

**M2 Out-of-Tree Ring 0 Drivers:**
* **`sys-xhci.sys` (`boot = true` on `aarch64`):** The first xHCI controller on PCI (class `0C:03:30`; the Pi's VL805), polled (INTx off): one command ring and one single-segment event ring, a page each; 32 slots at most; 64-byte contexts if the controller says so; DMA below 4 GiB without `AC64`. Every ring, context and buffer is cleaned after the CPU writes it and invalidated before the CPU reads it, as the Pi's PCIe does not snoop. At load it resets the controller, resets each connected root port and enumerates once, through hubs: each device is addressed (a full-speed ep0's packet size read and evaluated), its device and configuration descriptors read, and its first configuration set with every bulk and interrupt endpoint of its interfaces' first alternate settings (isochronous left out); a hub gets its slot context's hub fields, `SET_HUB_DEPTH` if SuperSpeed, its ports powered and reset, and low/full-speed devices below a high-speed hub its TT. `cfg` is empty. `\srv\usb0` holds a directory per device, named by its slot: `desc` (device descriptor, then the configuration's), `ep0` (a write is an 8-byte setup packet plus any OUT data, done at once; a read gives what the last IN request got; `SET_ADDRESS` and `SET_CONFIGURATION` are refused) and `ep<n>in`/`ep<n>out` per endpoint, where a read or write is one transfer of at most 64 KiB through a 64 KiB-aligned bounce buffer (a short packet ends a read). A stall is `MTOS_ERR_BROKEN_PIPE`, the controller's side of the endpoint already reset and its ring moved on (the class driver clears the device's halt through `ep0`); a transfer still running after 5 s has its endpoint stopped and skipped (`MTOS_ERR_TIMEOUT`). An interrupt IN read waits 20 ms, then answers `MTOS_ERR_TIMEOUT` and leaves its transfer queued, in the endpoint's own buffer, for the next read. Unload halts the controller before freeing its DMA. `test-qemu` loads it from `boot.bnd` (non-critical) on QEMU's `qemu-xhci` with a `usb-hub`, a `usb-mouse` on it and a `usb-storage` stick: the hub is listed, the mouse's interrupt endpoint times out, the stick's device descriptor reads again through `ep0` and it answers a SCSI `INQUIRY` over Bulk-Only Transport. DMA pages are zeroed by the driver (the kernel's `alloc_dma` does not), so a reload never meets the last load's TRBs.
* **`sys-usbstor.sys` (`boot = true` on `aarch64`):** A USB mass storage disk (Bulk-Only Transport, SCSI transparent command set, LUN 0; no UAS) as a client of `sys-xhci.sys`, published like `sys-virtio-blk.sys`: a root holding `data` and `bsize`, the device's own block size (a power of two up to 32 KiB); reads and writes start on a block, a read's count is cut to whole blocks, a write's must be whole. `cfg` is `usb=<srv>;srv=<name>;dev=auto|<slot>` (defaults `usb0`, `blk0`, `auto`). `init` only opens the usb channel and publishes; the disk is found at the first `Tattach`: the first device (or slot `dev`) whose `desc` has an interface 08/06/50 with a bulk IN and OUT endpoint, its `ep0` and endpoints opened, then `INQUIRY`, `TEST UNIT READY` until ready (10 s, a `REQUEST SENSE` clearing each failure), `READ CAPACITY(10)` (`(16)` when it saturates) and `MODE SENSE(6)`'s write-protect bit (none given: writable). One SCSI command moves at most 32 KiB; `READ`/`WRITE(10)` while the range fits in 32 bits, else `(16)`. A stalled data phase has its halt cleared and the CSW still read; a stalled CSW is cleared and read once more; a command failing with status 1 gets `REQUEST SENSE` and `MTOS_ERR_IO`; a phase error, a bad CSW or a failed transport gets Reset Recovery (class reset, then both halts cleared). `test-qemu` loads it from `boot.bnd` (non-critical) as `blk1` over `sys-xhci.sys` on the USB stick, a copy of the disk: `bsize` reads `512`, LBA 1 is the GPT header, a block near the end takes a write and reads it back, and `sys-fat.sys` on `blk1` reads `C:\README.TXT`.

### 7.3 5-Step Unload Quiesce Protocol (`MtUnloadDriver`)

1. **Delist** endpoint from `\srv\`.
2. **Drain & Flush:** Reject new requests with `MTOS_ERR_UNLOADING`; issue `Tflush` (`on_flush`) for each in-flight request and wait up to 1 s for them to end. Without `MTOS_UNLOAD_FORCE`, unload is refused with `MTOS_ERR_BUSY` (and undone) while fids are open on the driver's channels, such as a mount's root, or requests do not end; forced, the rest get `Rerror(MTOS_ERR_UNLOADING)` and so does every later request on its channels.
3. **Silence hardware:** Mask/unregister IRQ, quiesce DMA, run grace barrier ensuring no CPU remains in ISR/DPC. (M1: the IRQs are masked and their slots freed; step 5's wait for calls to drain is the barrier.)
4. **Teardown callback:** Call `on_unload(drv_ctx)`; abort if non-`MTOS_OK` unless forced.
5. **Audit & unmap:** Mark the driver dead and wait for every thread inside it to leave; delist, clunk the fids it holds as a client, free leaked pool and MMIO; with leaked DMA the image stays mapped (state `leaked`), else unmap and free `RX`/`R`/`RW` pages.

---

## 8. Boot Sequence & Kernel Initialization (`boot/efi` -> `mtoskrnl/ex`)

1. **UEFI Bootloader (`bootx64.efi` / `bootaa64.efi`):** Validates `mtoskrnl.exe` (`MT_KIND_KRNL`) + `boot.bnd` (amd64: `sys-virtio-blk.sys`, `sys-fat.sys`; aarch64: `sys-xhci.sys`, `sys-usbstor.sys`, `sys-fat.sys`), separates RAM HHDM and MMIO maps, exits boot services, jumps with `BootInfo`.
2. **Phase 0 (`mtoskrnl-ex`):** Initialize the HAL through `mtoskrnl-hal` (`early`: CPU and console; `init`: trap tables, MADT or DT) -> `mtoskrnl-ke-vm` (PFN DB from the `BootInfo` memory map, remove identity trampoline, reclaim `BootReclaimable`, start the heap; route page faults to it) -> `mtoskrnl-ke-ts` (`PerCpu`, scheduler, DPCs on the heap) -> `mtoskrnl-mm` -> `mtoskrnl-msg` -> `mtoskrnl-ns` -> `mtoskrnl-ps`.
3. **Phase 1 (`mtoskrnl-ex`):**
   * Wire `SyscallHandler`.
   * Initialize `mtoskrnl-drv` + built-in servers (`\proc\`, `\env\`, `\srv\`, `\vol\`, `\pipe\`, `\dev\`, `\net\`), wire `EndpointPublisher`, `ProcessHook`, mount `\dev\kdrv` and `\dev\dt` (logging `dt: <n> devices`), and start the poller (COM1 input, network timers).
   * Run the self-checks (`mtoskrnl/ex/src/check.rs`, one line each for `test-qemu`) in namespaces copied from the kernel's, until user-space tests replace them.
   * Load every boot-critical `SysDriver` entry of RAM `boot.bnd`, in bundle order; the bundle has no cfg field, so `mtoskrnl-ex` keeps a name -> cfg table: `sys-virtio-blk.sys` (`cfg = "transport=auto"`), `sys-fat.sys` (`cfg = "blk=blk0;part=auto"`), else empty.
   * Mount `\srv\fat0` at `C:\` via `mtoskrnl-ns` (`attach_args = ""`) and print `boot: C:\ mounted`.
   * Cache `C:\MTOS\Library\mtos.dll` section; bind `\lib\` -> `C:\MTOS\Library\`, then `C:\ProgramData\Library\` before it with `MTOS_BIND_CREATE` if it exists (snapshot binds).
   * Free RAM `BootBundle` pages back to `mtoskrnl-ke-vm` (`reclaim`).
   * Open `C:\MTOS\Programs\sm.exe` read-only and spawn it from the kernel process via `MtCreateProcess` (`MTOS_NS_COPY`, `cap_mask = MTOS_CAP_ALL`, `argv = ["C:\MTOS\Programs\sm.exe"]`, cwd `C:\`, stdin/stdout/stderr on one `\dev\cons` fid), then wait for it.
   * A failing step, or `sm.exe` exiting, prints `boot: <step>: <error>` (or `boot: C:\MTOS\Programs\sm.exe exited <code>`) and ends the boot thread; the kernel idles.

---

## 9. Verification Requirements & Deferred Scope

* `cargo xtask check-deps`: Verifies DAG edges (incl. `base/bootabi`, `base-ring` zero deps, `mtoskrnl-sv-net` -> `mtoskrnl-ke-vm`) and zero unallowlisted external deps.
* `cargo xtask check-safety`: Verifies `#![forbid(unsafe_code)]`, `SAFETY.md` files, deny lints, **and audits `smoltcp` + transitives' actual `unsafe` footprint** (**24A**).
* `cargo xtask check-elf`: Validates, for both architectures, `mtoskrnl.exe` (`MT_KIND_KRNL`), every `sys-*.sys` in that architecture's `boot.bnd` (amd64: `sys-virtio-blk.sys`, `sys-fat.sys`, `sys-test.sys`, `sys-ps2kbd.sys`, `sys-xhci.sys`, `sys-usbstor.sys`; aarch64: `sys-xhci.sys`, `sys-usbstor.sys`, `sys-fat.sys`, `sys-test.sys`), `mtos.dll` and the exes, as `build` (amd64) and `check-aarch64` leave them.
* `cargo xtask check-aarch64`: Compile-checks `mtoskrnl.exe` (`aarch64` QEMU `virt`), `bootaa64.efi`, `mtos.dll`, `sys-virtio-blk.sys`, `sys-fat.sys`, `sys-xhci.sys`, `sys-usbstor.sys` (excludes `sys-ps2kbd.sys`, **11A** / **22B**).
* `cargo xtask test-qemu`: Automated QEMU/OVMF `amd64` smoke test covering `COM1` RX, `cmd.exe` commands, and `a.exe | b.exe`.
* `cargo xtask test-qemu -a`: Boots `bootaa64.efi` and `mtoskrnl.exe` on QEMU `virt` (`cortex-a72`, AAVMF entering at EL2 like the Pi firmware, `acpi=off` so the firmware publishes the DT, `ramfb` so it offers GOP and the framebuffer console draws) and boots from a `usb-storage` disk on `qemu-xhci`, as the Pi does from its SSD: it waits for every self-check up to driver load/unload (`sys-test.sys`), then for Phase 1 to load `sys-xhci.sys`, `sys-usbstor.sys` and `sys-fat.sys` from `boot.bnd` and print `boot: C:\ mounted`, then types the same `cmd.exe` session as `test-qemu` at the PL011 once `sm.exe` prints `sm: starting C:\MTOS\Programs\cmd.exe`. The image carries the same programs, `mtos.dll`, config and `README.TXT` as amd64's; `xtask build [-a]` builds either from one per-architecture table (the bundle and the drivers put in `C:\MTOS\Drivers\`).
* **Deferred past M1:** Phase 2 `BackingPager` (**4A**), SMP/IPI (**5A**), driver crypto (**9C**), live NIC + IPv4 TCP/UDP (**24A**), `MTOS_WAIT_SHARED` (**18A**), bare-metal `mtoskrnl-hal-plat-pc` & Pi 4 `mtoskrnl-hal-plat-rpi`, in-house TCP/IP stack.
