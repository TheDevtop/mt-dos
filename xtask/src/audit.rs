// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Option Y (24A): smoltcp and what it pulls in are the only crates.io
//! code the kernel builds. Each is pinned to the version last reviewed,
//! with the number of `unsafe` tokens in its sources then: a new crate, a
//! new version or a changed count fails until someone reviews the crate
//! again and updates AUDIT.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// smoltcp 0.14.0's 18 are all in phy/sys (raw sockets, TAP, BPF), behind
// std and libc features the kernel leaves off. The other counts are the
// baseline as first fetched, not yet a line-by-line review.
const AUDIT: &[(&str, &str, usize)] = &[
    ("bitflags", "1.3.2", 19),
    ("byteorder", "1.5.1", 40),
    ("cfg-if", "1.0.5", 0),
    ("hash32", "0.3.1", 13),
    ("heapless", "0.9.4", 369),
    ("managed", "0.8.0", 0),
    ("smoltcp", "0.14.0", 18),
    ("stable_deref_trait", "1.2.1", 28),
];

/// The crates.io packages the workspace builds, as (name, version).
fn built(root: &Path) -> Result<Vec<(String, String)>, String> {
    let out = Command::new(env::var("CARGO").unwrap_or("cargo".into()))
        .current_dir(root)
        .args(["tree", "--workspace", "-e", "normal", "--prefix", "none", "-f", "{p}"])
        .output()
        .map_err(|e| format!("cargo tree: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo tree: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut v = Vec::new();
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        let l = l.trim_end_matches(" (*)");
        // Workspace crates show their directory.
        if l.is_empty() || l.contains(" (") {
            continue;
        }
        if let Some((n, ver)) = l.split_once(" v") {
            v.push((n.to_string(), ver.to_string()));
        }
    }
    v.sort();
    v.dedup();
    Ok(v)
}

/// check-deps: what is built is exactly AUDIT.
pub fn check_deps(root: &Path) -> Vec<String> {
    let got = match built(root) {
        Ok(v) => v,
        Err(e) => return vec![e],
    };
    let mut errs = Vec::new();
    for (n, v) in &got {
        match AUDIT.iter().find(|a| a.0 == n) {
            None => errs.push(format!("{n} {v}: crates.io crate not in the audit table")),
            Some(a) if a.1 != v => errs.push(format!("{n} {v}: audited at {}", a.1)),
            Some(_) => {}
        }
    }
    for a in AUDIT {
        if !got.iter().any(|(n, _)| n == a.0) {
            errs.push(format!("{} {}: audited but no longer built", a.0, a.1));
        }
    }
    errs
}

fn registry() -> PathBuf {
    let home = env::var("CARGO_HOME").map(PathBuf::from);
    home.unwrap_or_else(|_| PathBuf::from(env::var("HOME").unwrap_or_default()).join(".cargo")).join("registry/src")
}

// The crate's sources as cargo unpacked them.
fn source(name: &str, version: &str) -> Option<PathBuf> {
    let dir = format!("{name}-{version}");
    fs::read_dir(registry()).ok()?.filter_map(|e| e.ok()).map(|e| e.path().join(&dir)).find(|p| p.is_dir())
}

// `unsafe` as a word in the crate's .rs files, tests and examples aside.
fn count(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if p.is_dir() {
            if !["tests", "benches", "examples", "target"].iter().any(|s| p.ends_with(s)) {
                n += count(&p);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            let s = fs::read_to_string(&p).unwrap_or_default();
            n += s.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| *w == "unsafe").count();
        }
    }
    n
}

/// check-safety: reports each audited crate's unsafe count and fails on
/// any change.
pub fn check_safety() -> Vec<String> {
    let mut errs = Vec::new();
    for &(n, v, pinned) in AUDIT {
        let Some(dir) = source(n, v) else {
            errs.push(format!("{n} {v}: sources not found under {} (cargo fetch)", registry().display()));
            continue;
        };
        let got = count(&dir);
        println!("audit: {n} {v}: {got} unsafe");
        if got != pinned {
            errs.push(format!("{n} {v}: {got} unsafe, audited with {pinned}: review it and update AUDIT"));
        }
    }
    errs
}
