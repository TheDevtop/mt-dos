// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod audit;
mod elf;
mod font;
mod image;

const BASE: &[&str] = &[
    "base-abi",
    "base-bootabi",
    "base-ring",
    "base-proto",
    "base-rtl",
    "base-kabi",
];

const KRNL: &[&str] = &[
    "mtoskrnl-hal",
    "mtoskrnl-hal-core",
    "mtoskrnl-hal-cpu-amd64",
    "mtoskrnl-hal-cpu-aarch64",
    "mtoskrnl-hal-fw-acpi",
    "mtoskrnl-hal-fw-dt",
    "mtoskrnl-hal-plat-pc",
    "mtoskrnl-hal-plat-vm",
    "mtoskrnl-hal-plat-rpi",
    "mtoskrnl-ke-ts",
    "mtoskrnl-ke-vm",
    "mtoskrnl-mm",
    "mtoskrnl-msg",
    "mtoskrnl-ns",
    "mtoskrnl-ps",
    "mtoskrnl-drv",
    "mtoskrnl-sv-srv",
    "mtoskrnl-sv-proc",
    "mtoskrnl-sv-env",
    "mtoskrnl-sv-vol",
    "mtoskrnl-sv-dev",
    "mtoskrnl-sv-dt",
    "mtoskrnl-sv-pipe",
    "mtoskrnl-sv-net",
];

// mtos-design.md §5.3. Crates not listed are an error.
const DAG: &[(&str, &[&str])] = &[
    ("base-abi", &[]),
    ("base-bootabi", &[]),
    ("base-ring", &[]),
    ("base-proto", &["base-abi"]),
    ("base-rtl", &["base-abi"]),
    ("base-kabi", &["base-abi"]),
    ("mtoskrnl-hal-core", &["base-abi", "base-bootabi"]),
    ("mtoskrnl-hal-cpu-amd64", &["mtoskrnl-hal-core", "base-bootabi", "base-abi"]),
    ("mtoskrnl-hal-cpu-aarch64", &["mtoskrnl-hal-core", "base-bootabi", "base-abi"]),
    ("mtoskrnl-hal-fw-acpi", &["mtoskrnl-hal-core", "base-bootabi", "base-rtl", "base-abi"]),
    ("mtoskrnl-hal-fw-dt", &["mtoskrnl-hal-core", "base-bootabi", "base-rtl", "base-abi"]),
    ("mtoskrnl-hal-plat-pc", &["mtoskrnl-hal-core", "base-bootabi", "base-abi", "mtoskrnl-hal-fw-acpi"]),
    ("mtoskrnl-hal-plat-vm", &["mtoskrnl-hal-core", "base-bootabi", "base-abi", "mtoskrnl-hal-fw-acpi"]),
    ("mtoskrnl-hal-plat-rpi", &["mtoskrnl-hal-core", "mtoskrnl-hal-cpu-aarch64", "base-bootabi", "base-abi", "mtoskrnl-hal-fw-dt"]),
    (
        "mtoskrnl-hal",
        &[
            "mtoskrnl-hal-core",
            "mtoskrnl-hal-cpu-amd64",
            "mtoskrnl-hal-cpu-aarch64",
            "mtoskrnl-hal-fw-acpi",
            "mtoskrnl-hal-fw-dt",
            "mtoskrnl-hal-plat-vm",
            "mtoskrnl-hal-plat-rpi",
            "base-bootabi",
            "base-rtl",
            "base-abi",
        ],
    ),
    ("mtoskrnl-ke-vm", &["mtoskrnl-hal-core", "base-bootabi", "base-abi", "base-rtl"]),
    ("mtoskrnl-ke-ts", &["mtoskrnl-ke-vm", "mtoskrnl-hal-core", "base-abi", "base-rtl"]),
    ("mtoskrnl-mm", &["mtoskrnl-ke-vm", "mtoskrnl-ke-ts", "mtoskrnl-hal-core", "base-abi", "base-rtl"]),
    ("mtoskrnl-msg", &["base-proto", "base-ring", "mtoskrnl-ke-vm", "mtoskrnl-ke-ts", "base-abi"]),
    ("mtoskrnl-ns", &["mtoskrnl-msg", "base-proto", "mtoskrnl-ke-vm", "mtoskrnl-ke-ts", "base-abi"]),
    (
        "mtoskrnl-ps",
        &[
            "mtoskrnl-ns",
            "mtoskrnl-msg",
            "mtoskrnl-mm",
            "base-proto",
            "mtoskrnl-ke-vm",
            "mtoskrnl-ke-ts",
            "mtoskrnl-hal",
            "mtoskrnl-hal-core",
            "base-abi",
            "base-rtl",
        ],
    ),
    (
        "mtoskrnl-drv",
        &[
            "base-kabi",
            "mtoskrnl-mm",
            "mtoskrnl-ke-vm",
            "mtoskrnl-ke-ts",
            "mtoskrnl-hal",
            "mtoskrnl-hal-core",
            "mtoskrnl-msg",
            "base-proto",
            "base-rtl",
            "base-abi",
        ],
    ),
    ("mtoskrnl-sv-srv", &["mtoskrnl-msg", "base-proto", "mtoskrnl-ke-ts", "base-abi"]),
    ("mtoskrnl-sv-proc", &["mtoskrnl-ps", "mtoskrnl-msg", "base-proto", "mtoskrnl-ke-ts", "base-abi"]),
    ("mtoskrnl-sv-env", &["mtoskrnl-msg", "base-proto", "mtoskrnl-ke-ts", "base-abi"]),
    ("mtoskrnl-sv-vol", &["mtoskrnl-ns", "mtoskrnl-msg", "base-proto", "mtoskrnl-ke-ts", "base-abi"]),
    ("mtoskrnl-sv-dev", &["mtoskrnl-msg", "base-proto", "mtoskrnl-ke-ts", "mtoskrnl-hal-core", "base-abi"]),
    ("mtoskrnl-sv-dt", &["mtoskrnl-msg", "base-proto", "mtoskrnl-hal-core", "base-abi"]),
    (
        "mtoskrnl-sv-pipe",
        &["mtoskrnl-msg", "base-proto", "base-ring", "mtoskrnl-ke-vm", "mtoskrnl-ke-ts", "base-abi"],
    ),
    (
        "mtoskrnl-sv-net",
        &["mtoskrnl-msg", "base-proto", "base-ring", "mtoskrnl-ke-vm", "mtoskrnl-ke-ts", "base-abi", "smoltcp"],
    ),
    ("boot-vid", &["base-bootabi"]),
    ("boot-efi", &["boot-vid", "base-bootabi", "base-rtl", "base-abi"]),
    ("mtdll-sys", &["base-abi"]),
    ("mtdll-rt", &["mtdll-sys", "base-rtl", "base-abi"]),
    ("mtdll-ldr", &["mtdll-sys", "mtdll-rt", "base-rtl", "base-abi"]),
    ("mtdll-dll", &["mtdll-ldr", "mtdll-rt", "mtdll-sys", "base-abi"]),
    ("sdk-std", &["base-abi"]),
    ("sdk-kdrv", &["base-kabi", "base-proto", "base-abi"]),
    ("sdk-udrv", &["sdk-std", "base-proto", "base-ring", "base-abi"]),
    ("sdk-toml", &[]),
    ("usr-sm", &["sdk-std", "sdk-toml", "base-abi", "base-proto"]),
    ("usr-cmd", &["sdk-std", "base-abi", "base-proto"]),
    ("usr-a", &["sdk-std", "base-abi"]),
    ("usr-b", &["sdk-std", "base-abi"]),
    ("usr-dial", &["sdk-std"]),
    ("usr-ldrtest", &["base-abi"]),
    ("usr-stdtest", &["sdk-std", "base-abi"]),
];

const SYS_DEPS: &[&str] = &["sdk-kdrv", "base-kabi", "base-proto", "base-abi"];
// The Ring 3 drivers under drv/usr/.
const UDRV_DEPS: &[&str] = &["sdk-udrv", "sdk-std", "base-proto", "base-abi"];

// mtos-design.md §6.3: crates that must forbid unsafe.
const FORBID: &[&str] = &[
    "base-abi",
    "base-bootabi",
    "base-proto",
    "base-rtl",
    "mtoskrnl-msg",
    "mtoskrnl-ns",
    "mtoskrnl-ps",
    "mtoskrnl-sv-srv",
    "mtoskrnl-sv-proc",
    "mtoskrnl-sv-env",
    "mtoskrnl-sv-vol",
    "mtoskrnl-sv-dev",
    "mtoskrnl-sv-dt",
    "mtoskrnl-sv-pipe",
    "mtoskrnl-sv-net",
    "sdk-toml",
    "usr-sm",
    "usr-cmd",
    "usr-a",
    "usr-b",
    "usr-dial",
    "usr-stdtest",
    "udrv-genet",
    "udrv-kbd",
    "udrv-mou",
    "udrv-sd",
    "udrv-test",
    "udrv-vnet",
];

const MPL: &str = "This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.";

const UNSAFE_LINTS: &[&str] = &[
    "#![deny(unsafe_op_in_unsafe_fn)]",
    "#![deny(clippy::undocumented_unsafe_blocks)]",
    "#![deny(clippy::missing_safety_doc)]",
];

struct Crate {
    name: String,
    dir: PathBuf,
    deps: Vec<String>,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let crates = match load(&root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("xtask: {e}");
            return ExitCode::from(2);
        }
    };
    let errs = match cmd {
        "check-deps" => {
            let mut errs = checkdeps(&root, &crates);
            errs.extend(audit::check_deps(&root));
            errs
        }
        "check-safety" => {
            let mut errs = checksafety(&crates);
            errs.extend(checklegal(&root));
            errs.extend(audit::check_safety());
            errs
        }
        "font" => font::run(&root).err().into_iter().collect(),
        "build" => {
            let arch = if args.get(1).is_some_and(|a| a == "-a") { &image::AARCH64 } else { &image::AMD64 };
            image::build(&root, arch).err().into_iter().collect()
        }
        "test-qemu" => image::test_qemu(&root, args.get(1).is_some_and(|a| a == "-a")).err().into_iter().collect(),
        "run" => image::run_qemu(&root).err().into_iter().collect(),
        "check-aarch64" => image::check_aarch64(&root).err().into_iter().collect(),
        "check-elf" => elf::check(&root),
        _ => {
            eprintln!("usage: cargo xtask check-deps|check-safety|check-elf|check-aarch64|build [-a]|run|test-qemu [-a]|font");
            return ExitCode::from(2);
        }
    };
    for e in &errs {
        eprintln!("{cmd}: {e}");
    }
    if !errs.is_empty() {
        return ExitCode::from(1);
    }
    println!("{cmd}: ok ({} crates)", crates.len());
    ExitCode::SUCCESS
}

fn load(root: &Path) -> Result<Vec<Crate>, String> {
    let mut crates = Vec::new();
    for top in ["base", "mtoskrnl", "boot", "mtdll", "sdk", "usr", "drv"] {
        walk(&root.join(top), &mut crates)?;
    }
    Ok(crates)
}

fn walk(dir: &Path, crates: &mut Vec<Crate>) -> Result<(), String> {
    let manifest = dir.join("Cargo.toml");
    if manifest.is_file() {
        let s = fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
        if let Some(c) = parse(&s, dir) {
            crates.push(c);
        }
    }
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    let mut subs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    subs.sort();
    for p in subs {
        if !p.is_dir() || p.ends_with("target") || p.ends_with("src") {
            continue;
        }
        walk(&p, crates)?;
    }
    Ok(())
}

// Line-oriented: enough for the plain manifests in this tree.
fn parse(s: &str, dir: &Path) -> Option<Crate> {
    let mut name = None;
    let mut deps = Vec::new();
    let mut section = "";
    for line in s.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if section == "[package]" && k == "name" {
            name = Some(v.trim().trim_matches('"').to_string());
        }
        if section.ends_with("dependencies]") {
            deps.push(k.split('.').next().unwrap().to_string());
        }
    }
    Some(Crate { name: name?, dir: dir.to_path_buf(), deps })
}

fn checkdeps(root: &Path, crates: &[Crate]) -> Vec<String> {
    let mut errs = Vec::new();
    for c in crates {
        // The out-of-tree drivers under drv/, not mtoskrnl/drv.
        let allowed: Vec<&str> = if c.dir.starts_with(root.join("drv/usr")) {
            UDRV_DEPS.to_vec()
        } else if c.dir.starts_with(root.join("drv")) {
            SYS_DEPS.to_vec()
        } else if c.name == "mtoskrnl-ex" {
            BASE.iter().chain(KRNL).copied().collect()
        } else {
            match DAG.iter().find(|(n, _)| *n == c.name) {
                Some((_, a)) => a.to_vec(),
                None => {
                    errs.push(format!("{}: not in dependency table", c.name));
                    continue;
                }
            }
        };
        for d in &c.deps {
            if !allowed.contains(&d.as_str()) {
                errs.push(format!("{}: forbidden dependency {d}", c.name));
            }
        }
    }
    errs
}

fn checksafety(crates: &[Crate]) -> Vec<String> {
    let mut errs = Vec::new();
    for c in crates {
        let lib = c.dir.join("src/lib.rs");
        let path = if lib.is_file() { lib } else { c.dir.join("src/main.rs") };
        let src = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                errs.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let has = |l: &str| src.lines().any(|x| x.trim() == l);
        if !has("#![no_std]") {
            errs.push(format!("{}: missing #![no_std]", c.name));
        }
        if FORBID.contains(&c.name.as_str()) {
            if !has("#![forbid(unsafe_code)]") {
                errs.push(format!("{}: missing #![forbid(unsafe_code)]", c.name));
            }
            continue;
        }
        for l in UNSAFE_LINTS {
            if !has(l) {
                errs.push(format!("{}: missing {l}", c.name));
            }
        }
        if !c.dir.join("SAFETY.md").is_file() {
            errs.push(format!("{}: missing SAFETY.md", c.name));
        }
    }
    errs
}

// mtos-design.md §2.1 rule 16.
fn checklegal(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for top in ["base", "mtoskrnl", "boot", "mtdll", "sdk", "usr", "drv", "tgt", "xtask"] {
        sources(&root.join(top), &mut files);
    }
    let mut errs = Vec::new();
    for f in files {
        let first = match fs::read_to_string(&f) {
            Ok(s) => s.lines().next().unwrap_or("").to_string(),
            Err(e) => {
                errs.push(format!("{}: {e}", f.display()));
                continue;
            }
        };
        let rs = format!("// {MPL}");
        let ld = format!("/* {MPL} */");
        if first != rs && first != ld {
            errs.push(format!("{}: missing mpl 2.0 notice", f.display()));
        }
    }
    errs
}

fn sources(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() {
            if !p.ends_with("target") {
                sources(&p, files);
            }
            continue;
        }
        let ext = p.extension().and_then(|x| x.to_str());
        if ext == Some("rs") || ext == Some("ld") {
            files.push(p);
        }
    }
}
