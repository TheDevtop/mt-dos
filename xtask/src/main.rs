// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod font;
mod image;

const BASE: &[&str] = &[
    "dos-abi",
    "dos-boot-abi",
    "dos-ring",
    "dos-proto",
    "dos-rtl",
    "dos-kdrv-abi",
];

const KRNL: &[&str] = &[
    "dos-hal",
    "dos-hal-amd64",
    "dos-hal-aarch64",
    "dos-hal-acpi",
    "dos-hal-dt",
    "dos-hal-pc",
    "dos-hal-vm",
    "dos-hal-rpi",
    "dos-ke",
    "dos-mm-core",
    "dos-mm-section",
    "dos-msg",
    "dos-ns",
    "dos-ps",
    "dos-kdrv-loader",
    "dos-srv-srv",
    "dos-srv-proc",
    "dos-srv-env",
    "dos-srv-vol",
    "dos-srv-dev",
    "dos-srv-pipe",
    "dos-srv-net",
];

// mtdos-design.md §5.3. Crates not listed are an error.
const DAG: &[(&str, &[&str])] = &[
    ("dos-abi", &[]),
    ("dos-boot-abi", &[]),
    ("dos-ring", &[]),
    ("dos-proto", &["dos-abi"]),
    ("dos-rtl", &["dos-abi"]),
    ("dos-kdrv-abi", &["dos-abi"]),
    ("dos-hal", &["dos-abi", "dos-boot-abi"]),
    ("dos-hal-amd64", &["dos-hal", "dos-boot-abi", "dos-abi"]),
    ("dos-hal-aarch64", &["dos-hal", "dos-boot-abi", "dos-abi"]),
    ("dos-hal-acpi", &["dos-hal", "dos-boot-abi", "dos-rtl", "dos-abi"]),
    ("dos-hal-dt", &["dos-hal", "dos-boot-abi", "dos-rtl", "dos-abi"]),
    ("dos-hal-pc", &["dos-hal", "dos-boot-abi", "dos-abi", "dos-hal-acpi"]),
    ("dos-hal-vm", &["dos-hal", "dos-boot-abi", "dos-abi", "dos-hal-acpi"]),
    ("dos-hal-rpi", &["dos-hal", "dos-boot-abi", "dos-abi", "dos-hal-dt"]),
    ("dos-ke", &["dos-hal", "dos-abi", "dos-rtl"]),
    ("dos-mm-core", &["dos-ke", "dos-hal", "dos-boot-abi", "dos-abi", "dos-rtl"]),
    ("dos-mm-section", &["dos-mm-core", "dos-ke", "dos-hal", "dos-abi", "dos-rtl"]),
    ("dos-msg", &["dos-proto", "dos-ring", "dos-mm-core", "dos-ke", "dos-abi"]),
    ("dos-ns", &["dos-msg", "dos-proto", "dos-mm-core", "dos-ke", "dos-abi"]),
    (
        "dos-ps",
        &[
            "dos-ns",
            "dos-msg",
            "dos-mm-section",
            "dos-mm-core",
            "dos-ke",
            "dos-hal",
            "dos-abi",
            "dos-rtl",
        ],
    ),
    (
        "dos-kdrv-loader",
        &[
            "dos-kdrv-abi",
            "dos-mm-section",
            "dos-mm-core",
            "dos-ke",
            "dos-hal",
            "dos-msg",
            "dos-proto",
            "dos-rtl",
            "dos-abi",
        ],
    ),
    ("dos-srv-srv", &["dos-msg", "dos-proto", "dos-ke", "dos-abi"]),
    ("dos-srv-proc", &["dos-ps", "dos-msg", "dos-proto", "dos-ke", "dos-abi"]),
    ("dos-srv-env", &["dos-msg", "dos-proto", "dos-ke", "dos-abi"]),
    ("dos-srv-vol", &["dos-ns", "dos-msg", "dos-proto", "dos-ke", "dos-abi"]),
    ("dos-srv-dev", &["dos-msg", "dos-proto", "dos-ke", "dos-hal", "dos-abi"]),
    (
        "dos-srv-pipe",
        &["dos-msg", "dos-proto", "dos-ring", "dos-mm-core", "dos-ke", "dos-abi"],
    ),
    (
        "dos-srv-net",
        &["dos-msg", "dos-proto", "dos-ring", "dos-mm-core", "dos-ke", "dos-abi", "smoltcp"],
    ),
    ("dos-boot-vid", &["dos-boot-abi"]),
    ("dos-boot-efi", &["dos-boot-vid", "dos-boot-abi", "dos-rtl", "dos-abi"]),
    ("dos-dll-sys", &["dos-abi"]),
    ("dos-dll-rt", &["dos-dll-sys", "dos-rtl", "dos-abi"]),
    ("dos-dll-ldr", &["dos-dll-sys", "dos-dll-rt", "dos-rtl", "dos-abi"]),
    ("dos-dll", &["dos-dll-ldr", "dos-dll-rt", "dos-dll-sys", "dos-abi"]),
    ("dos-std", &["dos-abi"]),
    ("dos-kdrv-sdk", &["dos-kdrv-abi", "dos-proto", "dos-abi"]),
    ("dos-udrv-sdk", &["dos-std", "dos-proto", "dos-ring", "dos-abi"]),
    ("sm", &["dos-std", "dos-abi", "dos-proto"]),
    ("cmd", &["dos-std", "dos-abi", "dos-proto"]),
];

const SYS_DEPS: &[&str] = &["dos-kdrv-sdk", "dos-kdrv-abi", "dos-proto", "dos-abi"];

// mtdos-design.md §6.3: crates that must forbid unsafe.
const FORBID: &[&str] = &[
    "dos-abi",
    "dos-boot-abi",
    "dos-proto",
    "dos-rtl",
    "dos-msg",
    "dos-ns",
    "dos-ps",
    "dos-srv-srv",
    "dos-srv-proc",
    "dos-srv-env",
    "dos-srv-vol",
    "dos-srv-dev",
    "dos-srv-pipe",
    "dos-srv-net",
    "sm",
    "cmd",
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
        "check-deps" => checkdeps(&crates),
        "check-safety" => {
            let mut errs = checksafety(&crates);
            errs.extend(checklegal(&root));
            errs
        }
        "font" => font::run(&root).err().into_iter().collect(),
        "build" => image::build(&root).err().into_iter().collect(),
        "test-qemu" => image::test_qemu(&root).err().into_iter().collect(),
        "check-aarch64" => image::check_aarch64(&root).err().into_iter().collect(),
        "check-elf" => {
            println!("{cmd}: nothing to check yet");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("usage: cargo xtask check-deps|check-safety|check-elf|check-aarch64|build|test-qemu|font");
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
    for top in ["base", "doskrnl", "boot", "dosdll", "sdk", "sys", "drv"] {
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

fn checkdeps(crates: &[Crate]) -> Vec<String> {
    let mut errs = Vec::new();
    for c in crates {
        let allowed: Vec<&str> = if c.name.starts_with("sys-") {
            SYS_DEPS.to_vec()
        } else if c.name == "dos-exec" {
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

// mtdos-design.md §2.1 rule 16.
fn checklegal(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for top in ["base", "doskrnl", "boot", "dosdll", "sdk", "sys", "drv", "tgt", "xtask"] {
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
