// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Builds the boot artifacts, packs boot.bnd, writes the GPT + FAT32 disk
//! image, and boots it under QEMU/OVMF.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const BUILD_STD: [&str; 2] = ["-Zbuild-std=core,compiler_builtins,alloc", "-Zbuild-std-features=compiler-builtins-mem"];
const SECTOR: usize = 512;
const PART_KIB: usize = 64 * 1024;
const PART_LBA: usize = 2048;

fn run(cmd: &mut Command) -> Result<(), String> {
    let st = cmd.status().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if !st.success() {
        return Err(format!("{:?} failed: {st}", cmd.get_program()));
    }
    Ok(())
}

fn cargo(dir: &Path) -> Command {
    let mut c = Command::new(env::var("CARGO").unwrap_or("cargo".into()));
    c.current_dir(dir);
    c
}

/// Builds one package for an mtos target, linked with the given script
/// and extra linker arguments.
pub fn build_elf(root: &Path, ws: &Path, arch: &str, pkg: &str, script: &str, kind: &str, args: &[&str]) -> Result<(), String> {
    let spec = root.join(format!("tgt/{arch}-unknown-mtos.json"));
    let ld = format!("-Clink-arg=-T{}", root.join("tgt").join(script).display());
    let mut c = cargo(ws);
    c.args(["rustc", "-q", "-Zjson-target-spec"]).args(BUILD_STD).arg("--target").arg(&spec);
    // Unoptimized frames are several KiB each (base_proto::decode: 5.5),
    // too much for 16 KiB kernel stacks once messages nest. Debug
    // assertions stay on.
    c.args(["--config", "profile.dev.opt-level=1"]);
    c.args(["-p", pkg, kind, "--", &ld]);
    for a in args {
        c.arg(format!("-Clink-arg={a}"));
    }
    run(&mut c)
}

pub fn build_efi(root: &Path, triple: &str) -> Result<(), String> {
    let mut c = cargo(root);
    c.args(["build", "-q"]).args(BUILD_STD).args(["--target", triple, "-p", "boot-efi"]);
    run(&mut c)
}

/// MTDB v1: header, entries, then 4 KiB-aligned payloads. Each file is
/// (name, data, flags).
fn pack(files: &[(String, Vec<u8>, u32)]) -> Vec<u8> {
    let hdr = 32 + 88 * files.len();
    let mut off = hdr.next_multiple_of(4096);
    let mut b = vec![0u8; off];
    b[0..4].copy_from_slice(b"MTDB");
    b[4..8].copy_from_slice(&1u32.to_le_bytes());
    b[8..12].copy_from_slice(&(files.len() as u32).to_le_bytes());
    b[12..16].copy_from_slice(&(hdr as u32).to_le_bytes());
    for (i, (name, data, flags)) in files.iter().enumerate() {
        let e = 32 + 88 * i;
        b[e..e + 4].copy_from_slice(&1u32.to_le_bytes()); // SysDriver
        b[e + 4..e + 8].copy_from_slice(&flags.to_le_bytes());
        b[e + 8..e + 16].copy_from_slice(&(off as u64).to_le_bytes());
        b[e + 16..e + 24].copy_from_slice(&(data.len() as u64).to_le_bytes());
        b[e + 24..e + 26].copy_from_slice(&(name.len() as u16).to_le_bytes());
        b[e + 26..e + 26 + name.len()].copy_from_slice(name.as_bytes());
        b.resize(off, 0);
        b.extend_from_slice(data);
        off = b.len().next_multiple_of(4096);
    }
    let total = b.len() as u64;
    b[16..24].copy_from_slice(&total.to_le_bytes());
    b
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &x in b {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

// GUIDs as stored on disk (first three fields little-endian).
const ESP_TYPE: [u8; 16] = [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B];
const DISK_GUID: [u8; 16] = *b"MTOS disk guid  ";
const PART_GUID: [u8; 16] = *b"MTOS part guid  ";

fn gpt_header(total: usize, mine: usize, other: usize, entries_lba: usize, entries_crc: u32) -> [u8; 92] {
    let mut h = [0u8; 92];
    h[0..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[24..32].copy_from_slice(&(mine as u64).to_le_bytes());
    h[32..40].copy_from_slice(&(other as u64).to_le_bytes());
    h[40..48].copy_from_slice(&34u64.to_le_bytes());
    h[48..56].copy_from_slice(&((total - 34) as u64).to_le_bytes());
    h[56..72].copy_from_slice(&DISK_GUID);
    h[72..80].copy_from_slice(&(entries_lba as u64).to_le_bytes());
    h[80..84].copy_from_slice(&128u32.to_le_bytes());
    h[84..88].copy_from_slice(&128u32.to_le_bytes());
    h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let crc = crc32(&h);
    h[16..20].copy_from_slice(&crc.to_le_bytes());
    h
}

/// One GPT disk whose single partition is both the ESP and C:\.
fn disk(part: &[u8]) -> Vec<u8> {
    let psec = part.len() / SECTOR;
    let total = PART_LBA + psec + 2048;
    let mut d = vec![0u8; total * SECTOR];

    let m = &mut d[446..462];
    m[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    m[4] = 0xEE;
    m[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    m[8..12].copy_from_slice(&1u32.to_le_bytes());
    m[12..16].copy_from_slice(&((total - 1).min(u32::MAX as usize) as u32).to_le_bytes());
    d[510] = 0x55;
    d[511] = 0xAA;

    let mut entries = vec![0u8; 128 * 128];
    let e = &mut entries[..128];
    e[0..16].copy_from_slice(&ESP_TYPE);
    e[16..32].copy_from_slice(&PART_GUID);
    e[32..40].copy_from_slice(&(PART_LBA as u64).to_le_bytes());
    e[40..48].copy_from_slice(&((PART_LBA + psec - 1) as u64).to_le_bytes());
    for (i, c) in "MTOS".encode_utf16().enumerate() {
        e[56 + 2 * i..58 + 2 * i].copy_from_slice(&c.to_le_bytes());
    }
    let ecrc = crc32(&entries);
    let backup_entries = total - 33;
    d[2 * SECTOR..2 * SECTOR + entries.len()].copy_from_slice(&entries);
    d[backup_entries * SECTOR..backup_entries * SECTOR + entries.len()].copy_from_slice(&entries);
    d[SECTOR..SECTOR + 92].copy_from_slice(&gpt_header(total, 1, total - 1, 2, ecrc));
    let last = (total - 1) * SECTOR;
    d[last..last + 92].copy_from_slice(&gpt_header(total, total - 1, 1, backup_entries, ecrc));
    d[PART_LBA * SECTOR..PART_LBA * SECTOR + part.len()].copy_from_slice(part);
    d
}

/// Builds mtos.dll for arch into target/mtos-<arch>/, which it returns:
/// exes link against it there by its file name (-l:mtos.dll).
fn mtdll(root: &Path, arch: &str) -> Result<PathBuf, String> {
    let out = root.join(format!("target/mtos-{arch}"));
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    build_elf(root, root, arch, "mtdll-dll", "dll.ld", "--lib", &MTDLL_ARGS)?;
    let dll = out.join("mtos.dll");
    fs::copy(root.join(format!("target/{arch}-unknown-mtos/debug/libmtos.so")), &dll).map_err(|e| format!("{}: {e}", dll.display()))?;
    Ok(out)
}

fn read(p: &Path) -> Result<Vec<u8>, String> {
    fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// What the two images differ in.
pub struct Arch {
    pub name: &'static str,
    pub machine: u16,
    efi: &'static str,
    loader: &'static str,
    /// boot.bnd, in load order: (driver package, MTDB flags).
    pub drivers: &'static [(&'static str, u32)],
    // Drivers also put in C:\MTOS\Drivers\, for sm.exe to load.
    on_disk: &'static [&'static str],
}

// sys-test.sys, sys-ps2kbd.sys, sys-xhci.sys and sys-usbstor.sys are for
// test-qemu's checks, not boot-critical; sm.exe loads sys-ps2kbd.sys from
// \drv\.
pub const AMD64: Arch = Arch {
    name: "amd64",
    machine: base_rtl::elf64::EM_X86_64,
    efi: "x86_64-unknown-uefi",
    loader: "BOOTX64.EFI",
    drivers: &[
        ("sys-virtio-blk", MTDB_FLAG_BOOT_CRITICAL),
        ("sys-fat", MTDB_FLAG_BOOT_CRITICAL),
        ("sys-test", 0),
        ("sys-ps2kbd", 0),
        ("sys-xhci", 0),
        ("sys-usbstor", 0),
    ],
    on_disk: &["sys-ps2kbd", "sys-fat"],
};

// C:\ from a USB disk, as on the Pi; sys-test.sys for the checks.
pub const AARCH64: Arch = Arch {
    name: "aarch64",
    machine: base_rtl::elf64::EM_AARCH64,
    efi: "aarch64-unknown-uefi",
    loader: "BOOTAA64.EFI",
    drivers: &[
        ("sys-xhci", MTDB_FLAG_BOOT_CRITICAL),
        ("sys-usbstor", MTDB_FLAG_BOOT_CRITICAL),
        ("sys-fat", MTDB_FLAG_BOOT_CRITICAL),
        ("sys-test", 0),
    ],
    on_disk: &["sys-fat"],
};

/// The file cargo leaves for driver package p.
pub fn driver_lib(p: &str) -> String {
    format!("lib{}.so", p.replace('-', "_"))
}

/// The Ring 3 drivers in C:\MTOS\Drivers\, on both: (package, binary),
/// installed as <binary>.exe.
pub const UDRVS: [(&str, &str); 6] = [
    ("udrv-genet", "udrv-genet"),
    ("udrv-kbd", "udrv-kbd"),
    ("udrv-mou", "udrv-mou"),
    ("udrv-sd", "udrv-sd"),
    ("udrv-test", "udrv-test"),
    ("udrv-vnet", "udrv-vnet"),
];

/// Builds everything for arch and returns the disk image path.
pub fn build(root: &Path, arch: &Arch) -> Result<PathBuf, String> {
    let (a, drv) = (arch.name, root.join("drv"));
    build_efi(root, arch.efi)?;
    build_elf(root, root, a, "mtoskrnl-ex", "krnl.ld", "--bins", &[])?;
    for (p, _) in arch.drivers {
        build_elf(root, &drv, a, p, "sys.ld", "--lib", &[])?;
    }

    let out = mtdll(root, a)?;
    let dll = out.join("mtos.dll");
    let lib = format!("-L{}", out.display());
    for (p, _) in PROGRAMS {
        build_elf(root, root, a, p, "exe.ld", "--bins", &[&lib])?;
    }
    for (p, _) in UDRVS {
        build_elf(root, &drv, a, p, "exe.ld", "--bins", &[&lib])?;
    }
    let dd = drv.join(format!("target/{a}-unknown-mtos/debug"));
    let mut files = Vec::new();
    for (p, flags) in arch.drivers {
        files.push((format!("{p}.sys"), read(&dd.join(driver_lib(p)))?, *flags));
    }
    let bnd = pack(&files);
    let bnd_path = out.join("boot.bnd");
    fs::write(&bnd_path, &bnd).map_err(|e| format!("{}: {e}", bnd_path.display()))?;

    let readme = out.join("README.TXT");
    fs::write(&readme, README).map_err(|e| format!("{}: {e}", readme.display()))?;
    let td = root.join(format!("target/{a}-unknown-mtos/debug"));
    let mut copies = vec![
        (root.join(format!("target/{}/debug/boot-efi.efi", arch.efi)), format!("/EFI/BOOT/{}", arch.loader)),
        (td.join("mtoskrnl"), "/MTOS/mtoskrnl.exe".into()),
        (bnd_path, "/MTOS/boot.bnd".into()),
        (readme, "/README.TXT".into()),
        (dll, "/MTOS/Library/mtos.dll".into()),
        (root.join("cfg/drivers.toml"), "/MTOS/Config/drivers.toml".into()),
        (root.join("cfg/mounts"), "/MTOS/Config/mounts".into()),
        (root.join("cfg/net"), "/MTOS/Config/net".into()),
    ];
    for p in arch.on_disk {
        copies.push((dd.join(driver_lib(p)), format!("/MTOS/Drivers/{p}.sys")));
    }
    for (_, bin) in UDRVS {
        copies.push((dd.join(bin), format!("/MTOS/Drivers/{bin}.exe")));
    }
    for (_, bin) in PROGRAMS {
        copies.push((td.join(bin), format!("/MTOS/Programs/{bin}.exe")));
    }
    image(&out, copies)
}

// The FAT32 partition with DIRS and copies (source, path on it), wrapped
// in a GPT disk image in out.
fn image(out: &Path, copies: Vec<(PathBuf, String)>) -> Result<PathBuf, String> {
    let part = out.join("part.img");
    let _ = fs::remove_file(&part);
    let kib = PART_KIB.to_string();
    run(Command::new("mkfs.fat").args(["-F", "32", "-s", "1", "-n", "MTOS", "-C"]).arg(&part).arg(&kib).stdout(Stdio::null()))?;
    let img = |s: &str| format!("::{s}");
    run(Command::new("mmd").arg("-i").arg(&part).args(DIRS.map(img)))?;
    for (src, dst) in copies {
        run(Command::new("mcopy").arg("-o").arg("-i").arg(&part).arg(src).arg(img(&dst)))?;
    }

    let disk_path = out.join("disk.img");
    fs::write(&disk_path, disk(&read(&part)?)).map_err(|e| format!("{}: {e}", disk_path.display()))?;
    println!("build: wrote {}", disk_path.display());
    Ok(disk_path)
}

const MTDB_FLAG_BOOT_CRITICAL: u32 = 1;
// The exes in C:\MTOS\Programs\: (package, binary), installed as <binary>.exe.
pub const PROGRAMS: [(&str, &str); 7] = [
    ("usr-sm", "sm"),
    ("usr-cmd", "cmd"),
    ("usr-dial", "dial"),
    ("usr-a", "a"),
    ("usr-b", "b"),
    ("usr-ldrtest", "ldrtest"),
    ("usr-stdtest", "stdtest"),
];
const MTDLL_ARGS: [&str; 2] = ["-soname=mtos.dll", "-eLdrInitializeThunk"];
// Parents before children: mmd does not make them.
const DIRS: [&str; 15] = [
    "/EFI",
    "/EFI/BOOT",
    "/MTOS",
    "/MTOS/Programs",
    "/MTOS/Library",
    "/MTOS/Drivers",
    "/MTOS/Config",
    "/Programs",
    "/ProgramData",
    "/ProgramData/Config",
    "/ProgramData/Drivers",
    "/ProgramData/Library",
    "/Home",
    "/Home/Documents",
    "/Home/Music",
];
// C:\README.TXT; mtoskrnl-ex's checks read it back.
const README: &str = "Welcome to MTOS.\n";

// Typed through QEMU's monitor once a line comes: on amd64 into the PS/2
// keyboard for the kernel's check, on aarch64 into the USB keyboard at
// cmd.exe (dir \Vol\, Shift and all).
const PS2_KEYS: (&str, &str) = ("kbd: ready", "sendkey h\nsendkey i\nsendkey ret\n");
const USB_KEYS: (&str, &str) = (
    "mmio ok",
    "sendkey d\nsendkey i\nsendkey r\nsendkey spc\nsendkey backslash\nsendkey shift-v\nsendkey o\nsendkey l\nsendkey backslash\nsendkey ret\n",
);

// What the boot must print, in order, up to sm.exe.
const EXPECT: [&str; 39] = [
    "MTOS boot ok",
    "mtoskrnl ok",
    "hal: gdt idt ok",
    "acpi: ",
    "mem: ",
    "vm: ",
    "ts: timer ",
    "hal: user copy fixup ok",
    "hal: paging ok",
    "vm: heap ok",
    "vm: dma ok",
    "vm: mmio ok",
    "ts: sleep ok",
    "ts: preempt futex ok",
    "ts: dpc ok",
    "ts: ring ok",
    "ns: walk read ok",
    "msg: async reply ok",
    "msg: async read ok",
    "ps: user process ok",
    "sv: dev ok",
    "sv: pipe ok",
    "sv: srv post ok",
    "sv: env vol ok",
    "sv: proc ok",
    "sv: net ok",
    "sv: dt ok",
    "drv: load unload ok",
    "drv: virtio-blk ok",
    "drv: fat ok",
    "kbd: ready",
    "drv: ps2kbd ok",
    "drv: xhci ok",
    "drv: usbstor ok",
    "sys-virtio-blk: blk0: ",
    "boot: C:\\ mounted",
    "sm: ps2kbd: loaded",
    "udrv-sd: sd0: 8388608 sectors",
    "sm: fat_sd: loaded",
];

// What the aarch64 boot must print, in order, up to sm.exe: its checks,
// C:\ from the USB disk, then the USB keyboard and mouse.
const EXPECT_AARCH64: [&str; 34] = [
    "MTOS boot ok",
    "mtoskrnl ok",
    "hal: vectors ok",
    "dt: ",
    "mem: ",
    "vm: ",
    "ts: timer ",
    "dt: ",
    "hal: user copy fixup ok",
    "hal: paging ok",
    "vm: heap ok",
    "vm: dma ok",
    "vm: mmio ok",
    "ts: sleep ok",
    "ts: preempt futex ok",
    "ts: dpc ok",
    "ts: ring ok",
    "ns: walk read ok",
    "msg: async reply ok",
    "msg: async read ok",
    "ps: user process ok",
    "sv: dev ok",
    "sv: pipe ok",
    "sv: srv post ok",
    "sv: env vol ok",
    "sv: proc ok",
    "sv: net ok",
    "sv: dt ok",
    "drv: load unload ok",
    "sys-usbstor: blk0: ",
    "boot: C:\\ mounted",
    "udrv-kbd: kbd1: \\usb\\",
    "udrv-mou: mou0: \\usb\\",
    "udrv-vnet: ether0: 525400123456",
];

// Then sm.exe and cmd.exe, on both: each line to wait for, and what to
// type at the console UART once it comes. Nothing expected may be in what was typed, as
// \dev\cons echoes it.
const SESSION: [(&str, &str); 18] = [
    ("sm: starting C:\\MTOS\\Programs\\cmd.exe", "dir C:\\\n"),
    ("<DIR> EFI", ""),
    ("<DIR> MTOS", ""),
    ("<DIR> Programs", ""),
    ("<DIR> ProgramData", ""),
    ("<DIR> Home", ""),
    ("README.TXT", "type C:\\README.TXT\n"),
    ("Welcome to MTOS.", "dir \\vol\\\n"),
    ("         0 C", "a.exe | b.exe\n"),
    ("HELLO, PIPE", ""),
    ("SECOND LINE", ""),
    ("b.exe: 24 bytes", "ldrtest.exe\n"),
    ("stdtest: ok", ""),
    ("ldrtest: ok", ""),
    ("ldrtest: fini", "cd MTOS\ncd\n"),
    ("C:\\MTOS", "type \\utest\\status\n"),
    ("dma ok", ""),
    ("ram refused", ""),
];

// The amd64 session goes on to D:\, the SD card in QEMU's sdhci-pci.
const SESSION_AMD64: [(&str, &str); 5] = [
    ("mmio ok", "dir D:\\\n"),
    ("README.TXT", "type D:\\README.TXT\n"),
    ("Welcome to MTOS.", "dir \\vol\\\n"),
    ("         0 D", "exit\n"),
    ("boot: C:\\MTOS\\Programs\\sm.exe exited 0", ""),
];

// The aarch64 session goes on at the USB keyboard (USB_KEYS), then dials
// the host through the virtio NIC: QEMU's user networking takes 10.0.2.2
// to the host, where echo_server listens on {port}.
const SESSION_AARCH64: [(&str, &str); 4] = [
    ("mmio ok", ""),
    ("         0 C", "a.exe | dial.exe tcp!10.0.2.2!{port}\n"),
    ("net: HELLO, PIPE", "exit\n"),
    ("boot: C:\\MTOS\\Programs\\sm.exe exited 0", ""),
];

// Builds the image and returns QEMU/OVMF set to boot it, COM1 on stdio.
fn qemu(root: &Path) -> Result<Command, String> {
    let disk = build(root, &AMD64)?;
    let code = env::var("OVMF_CODE").unwrap_or("/usr/share/edk2/ovmf/OVMF_CODE.fd".into());
    let vars_src = env::var("OVMF_VARS").unwrap_or("/usr/share/edk2/ovmf/OVMF_VARS.fd".into());
    let vars = root.join("target/mtos-amd64/vars.fd");
    fs::copy(&vars_src, &vars).map_err(|e| format!("{vars_src}: {e}"))?;
    // The USB stick of xhci_ok and usbstor_ok: a copy of the disk.
    let stick = root.join("target/mtos-amd64/stick.img");
    fs::copy(&disk, &stick).map_err(|e| format!("{}: {e}", stick.display()))?;
    // D:\: another copy, on an SDHC card, which QEMU wants a power of two.
    let sd = root.join("target/mtos-amd64/sd.img");
    fs::copy(&disk, &sd).map_err(|e| format!("{}: {e}", sd.display()))?;
    fs::OpenOptions::new()
        .write(true)
        .open(&sd)
        .and_then(|f| f.set_len(4 << 30))
        .map_err(|e| format!("{}: {e}", sd.display()))?;
    let mut c = Command::new("qemu-system-x86_64");
    c.args(["-machine", "q35", "-cpu", "max", "-m", "256M", "-smp", "1"])
        .args(["-nodefaults", "-device", "VGA", "-serial", "stdio", "-no-reboot"])
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,readonly=on,file={code}"))
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars.display()))
        .arg("-drive")
        .arg(format!("if=none,id=disk,format=raw,file={}", disk.display()))
        .args(["-device", "virtio-blk-pci,drive=disk"])
        .args(["-device", "qemu-xhci,id=xhci", "-device", "usb-hub,bus=xhci.0,port=1"])
        .args(["-device", "usb-mouse,bus=xhci.0,port=1.1"])
        .arg("-drive")
        .arg(format!("if=none,id=stick,format=raw,file={}", stick.display()))
        .args(["-device", "usb-storage,bus=xhci.0,port=2,drive=stick"])
        .args(["-device", "sdhci-pci"])
        .arg("-drive")
        .arg(format!("if=none,id=sd,format=raw,file={}", sd.display()))
        .args(["-device", "sd-card,drive=sd"]);
    Ok(c)
}

/// Boots the image to play with: type at COM1 in this terminal or at the
/// PS/2 keyboard in QEMU's window.
pub fn run_qemu(root: &Path) -> Result<(), String> {
    run(&mut qemu(root)?)
}

// Builds the aarch64 image and returns QEMU virt/AAVMF set to boot it from
// a USB disk on an xHCI, as the Pi boots from its SSD, the PL011 on stdio
// and a ramfb for GOP.
fn qemu_aarch64(root: &Path) -> Result<Command, String> {
    let disk = build(root, &AARCH64)?;
    let code = env::var("AAVMF_CODE").unwrap_or("/usr/share/AAVMF/AAVMF_CODE.fd".into());
    let vars_src = env::var("AAVMF_VARS").unwrap_or("/usr/share/AAVMF/AAVMF_VARS.fd".into());
    let vars = root.join("target/mtos-aarch64/vars.fd");
    fs::copy(&vars_src, &vars).map_err(|e| format!("{vars_src}: {e}"))?;
    // edk2 publishes the device tree only when QEMU gives it no ACPI; with
    // virtualization it runs at EL2, as the Pi's firmware does.
    let mut c = Command::new("qemu-system-aarch64");
    c.args(["-machine", "virt,acpi=off,virtualization=on", "-cpu", "cortex-a72", "-m", "256M", "-smp", "1"])
        .args(["-nodefaults", "-device", "ramfb", "-serial", "stdio", "-no-reboot"])
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,readonly=on,file={code}"))
        .arg("-drive")
        .arg(format!("if=pflash,format=raw,file={}", vars.display()))
        .arg("-drive")
        .arg(format!("if=none,id=disk,format=raw,file={}", disk.display()))
        .args(["-device", "qemu-xhci,id=xhci", "-device", "usb-storage,bus=xhci.0,drive=disk"])
        .args(["-device", "usb-kbd,bus=xhci.0", "-device", "usb-mouse,bus=xhci.0"])
        .args(["-global", "virtio-mmio.force-legacy=false"])
        // sm hands udrv-vnet the first virtio-mmio window in the DT, the
        // lowest; QEMU fills the highest first unless told.
        .args(["-netdev", "user,id=net0", "-device", "virtio-net-device,netdev=net0,bus=virtio-mmio-bus.0"]);
    Ok(c)
}

/// Boots the image and waits for each expected line: amd64 through the
/// cmd.exe session, aarch64 (-a) through the kernel's checks.
pub fn test_qemu(root: &Path, aarch64: bool) -> Result<(), String> {
    let arch = if aarch64 { "aarch64" } else { "amd64" };
    let monitor = root.join(format!("target/mtos-{arch}/monitor.sock"));
    let _ = fs::remove_file(&monitor);
    let mut c = if aarch64 { qemu_aarch64(root)? } else { qemu(root)? };
    let mut child = c
        .args(["-display", "none"])
        .arg("-monitor")
        .arg(format!("unix:{},server=on,wait=off", monitor.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{:?}: {e}", c.get_program()))?;

    let mut serial = child.stdin.take().ok_or("no qemu stdin")?;
    let (tx, rx) = mpsc::channel();
    let stdout = child.stdout.take().ok_or("no qemu stdout")?;
    thread::spawn(move || {
        for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            if tx.send(String::from_utf8_lossy(&line).trim_end().to_string()).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let port = echo_server()?.to_string();
    let steps: Vec<(&str, String)> = match aarch64 {
        true => EXPECT_AARCH64.iter().map(|e| (*e, "")).chain(SESSION).chain(SESSION_AARCH64).map(|(e, t)| (e, t.replace("{port}", &port))).collect(),
        false => EXPECT.iter().map(|e| (*e, "")).chain(SESSION).chain(SESSION_AMD64).map(|(e, t)| (e, t.to_string())).collect(),
    };
    let keys = if aarch64 { USB_KEYS } else { PS2_KEYS };
    let mut next = 0;
    let mut err = None;
    while next < steps.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = rx.recv_timeout(left) else {
            err = Some(format!("timed out waiting for {:?}", steps[next].0));
            break;
        };
        println!("| {line}");
        if line.contains("[BOOT-ERR]") || line.starts_with("trap ") || line.starts_with("panic: ") {
            err = Some(format!("boot failed: {line}"));
            break;
        }
        if line.contains(steps[next].0) {
            if let Err(e) = serial.write_all(steps[next].1.as_bytes()) {
                err = Some(format!("qemu stdin: {e}"));
                break;
            }
            next += 1;
        }
        if line.contains(keys.0) {
            if let Err(e) = UnixStream::connect(&monitor).and_then(|mut m| m.write_all(keys.1.as_bytes())) {
                err = Some(format!("{}: {e}", monitor.display()));
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

// dial.exe's far end: answers the first thing it reads with "net: " and
// that in upper case, then hangs up.
fn echo_server() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("listen: {e}"))?;
    let port = l.local_addr().map_err(|e| format!("listen: {e}"))?.port();
    thread::spawn(move || {
        let Ok((mut s, _)) = l.accept() else {
            return;
        };
        let mut b = [0u8; 1024];
        if let Ok(n) = s.read(&mut b) {
            let _ = s.write_all(format!("net: {}", String::from_utf8_lossy(&b[..n]).to_uppercase()).as_bytes());
        }
    });
    Ok(port)
}

/// Builds every image the aarch64 gate covers: the aarch64 disk image's,
/// and sys-virtio-blk.sys, which it does not carry.
pub fn check_aarch64(root: &Path) -> Result<(), String> {
    build(root, &AARCH64)?;
    build_elf(root, &root.join("drv"), "aarch64", "sys-virtio-blk", "sys.ld", "--lib", &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
