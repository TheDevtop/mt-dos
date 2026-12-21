// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The session manager, C:\MTOS\Programs\sm.exe, the first process
//! (mtos-design.md §11.1): binds \cfg\, \drv\ and \bin\, loads the
//! drivers in \cfg\drivers.toml that the boot has not, mounts what
//! \cfg\mounts lists, then runs cmd.exe and exits with its exit code.
//! A bad entry is logged and skipped: the shell still comes up.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_BIND_AFTER, MTOS_BIND_BEFORE, MTOS_BIND_CREATE, MTOS_BIND_REPLACE, MTOS_CAP_ALL, MTOS_NS_COPY};
use sdk_std::{OREAD, Process, eprintln, println};
use sdk_toml::{Table, Value};

sdk_std::exe!(main);

const CMD: &str = "C:\\MTOS\\Programs\\cmd.exe";
const DRIVERS: &str = "\\cfg\\drivers.toml";
const MOUNTS: &str = "\\cfg\\mounts";

#[cfg(target_arch = "x86_64")]
const ARCH: &str = "amd64";
#[cfg(target_arch = "aarch64")]
const ARCH: &str = "aarch64";

// fsdir-design.md §4.1, overrides bound before the defaults.
const BINDS: [(&str, &str, u32); 5] = [
    ("C:\\MTOS\\Config", "\\cfg", MTOS_BIND_REPLACE),
    ("C:\\ProgramData\\Config", "\\cfg", MTOS_BIND_BEFORE | MTOS_BIND_CREATE),
    ("C:\\MTOS\\Drivers", "\\drv", MTOS_BIND_REPLACE),
    ("C:\\ProgramData\\Drivers", "\\drv", MTOS_BIND_BEFORE | MTOS_BIND_CREATE),
    ("C:\\MTOS\\Programs", "\\bin", MTOS_BIND_REPLACE),
];

fn main() -> i32 {
    for (src, dst, mode) in BINDS {
        // The overrides are optional: a disk without them still boots.
        if let Err(e) = sdk_std::bind(src, dst, mode)
            && mode == MTOS_BIND_REPLACE
        {
            eprintln!("sm: bind {src} {dst}: error {e}");
        }
    }
    match read(DRIVERS) {
        Ok(s) => drivers(&s),
        Err(e) => eprintln!("sm: {e}"),
    }
    match read(MOUNTS) {
        Ok(s) => mounts(&s),
        Err(e) => eprintln!("sm: {e}"),
    }

    let stdio = [sdk_std::stdin(), sdk_std::stdout(), sdk_std::stderr()];
    println!("sm: starting {CMD}");
    let r = sdk_std::open(CMD, OREAD)
        .and_then(|exe| Process::spawn(&exe, &[CMD], stdio, MTOS_NS_COPY, MTOS_CAP_ALL))
        .and_then(|p| p.wait());
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sm: {CMD}: error {e}");
            1
        }
    }
}

fn read(path: &str) -> Result<String, String> {
    let b = sdk_std::open(path, OREAD).and_then(|f| f.read_to_end()).map_err(|e| format!("{path}: error {e}"))?;
    String::from_utf8(b).map_err(|_| format!("{path}: not utf-8"))
}

fn drivers(src: &str) {
    let tables = match sdk_toml::parse(src) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("sm: {DRIVERS}:{}: {}", e.line, e.msg);
            return;
        }
    };
    for t in &tables {
        let Some(name) = t.name.strip_prefix("driver.") else {
            continue;
        };
        match driver(t) {
            Ok(Some(id)) => println!("sm: {name}: loaded, id {id}"),
            Ok(None) => {}
            Err(e) => eprintln!("sm: {name}: {e}"),
        }
    }
}

// Loads the driver t describes; None if it is not for this boot.
fn driver(t: &Table) -> Result<Option<u32>, String> {
    // Phase 1 loaded these from boot.bnd.
    if t.get("boot").and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    if t.get("arch").is_some_and(|a| a.as_str() != Some(ARCH)) {
        return Ok(None);
    }
    let path = t.get("path").and_then(Value::as_str).ok_or("no path")?;
    if t.get("ring").and_then(Value::as_str) != Some("kernel") {
        return Err(String::from("only ring = \"kernel\" is supported"));
    }
    let cfg = match t.get("cfg") {
        None => "",
        Some(v) => v.as_str().ok_or("cfg is not a string")?,
    };
    let mut ports = Vec::new();
    if let Some(v) = t.get("ports") {
        for p in v.as_array().ok_or("ports is not an array")? {
            let p = p.as_int().and_then(|n| u16::try_from(n).ok()).ok_or("bad port")?;
            ports.push(p);
        }
    }
    let f = sdk_std::open(path, OREAD).map_err(|e| format!("{path}: error {e}"))?;
    let id = sdk_std::load_driver(&f, cfg.as_bytes(), &ports).map_err(|e| format!("{path}: error {e}"))?;
    Ok(Some(id))
}

// Lines of <drive_or_prefix> <srv_name> <mode> [attach_args].
fn mounts(src: &str) {
    for (n, line) in src.lines().enumerate() {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.is_empty() || w[0].starts_with('#') {
            continue;
        }
        if let Err(e) = mount(&w) {
            eprintln!("sm: {MOUNTS}:{}: {e}", n + 1);
        }
    }
}

fn mount(w: &[&str]) -> Result<(), String> {
    if w.len() != 3 && w.len() != 4 {
        return Err(String::from("want <drive_or_prefix> <srv_name> <mode> [attach_args]"));
    }
    let mode = match w[2] {
        "replace" => MTOS_BIND_REPLACE,
        "before" => MTOS_BIND_BEFORE,
        "after" => MTOS_BIND_AFTER,
        _ => return Err(format!("bad mode {}", w[2])),
    };
    let srv = format!("\\srv\\{}", w[1]);
    let f = sdk_std::walk(&srv).map_err(|e| format!("{srv}: error {e}"))?;
    let args = w.get(3).map_or(&b""[..], |a| a.as_bytes());
    sdk_std::mount(&f, w[0], mode, args).map_err(|e| format!("{}: error {e}", w[0]))
}
