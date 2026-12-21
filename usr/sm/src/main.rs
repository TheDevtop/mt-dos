// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The session manager, C:\MTOS\Programs\sm.exe, the first process
//! (mtos-design.md §11.1): binds \cfg\, \drv\ and \bin\, loads the
//! drivers in \cfg\drivers.toml that the boot has not (Ring 3 ones in a
//! clean namespace, waiting for them to post their \srv\ name), writes
//! \cfg\net's lines to \net\ipifc, mounts what \cfg\mounts lists, then
//! runs cmd.exe and exits with its exit code. A bad entry is logged and skipped: the shell still comes up.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{
    MTOS_BIND_AFTER, MTOS_BIND_BEFORE, MTOS_BIND_CREATE, MTOS_BIND_REPLACE, MTOS_CAP_ALL, MTOS_CAP_HW_ACCESS, MTOS_CAP_MOUNT,
    MTOS_NS_CLEAN, MTOS_NS_COPY,
};
use base_proto::Stat;
use sdk_std::{OREAD, OWRITE, Process, eprintln, println};
use sdk_toml::{Table, Value};

sdk_std::exe!(main);

const CMD: &str = "C:\\MTOS\\Programs\\cmd.exe";
const DRIVERS: &str = "\\cfg\\drivers.toml";
const MOUNTS: &str = "\\cfg\\mounts";
const NET: &str = "\\cfg\\net";
const IPIFC: &str = "\\net\\ipifc";
const DT: &str = "\\dev\\dt";
// How long a Ring 3 driver has to post its \srv\ name, in 10 ms waits.
const POST_WAITS: u32 = 500;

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
    // The Ring 3 drivers' handles, kept while the session runs.
    let _servers = match read(DRIVERS) {
        Ok(s) => drivers(&s),
        Err(e) => {
            eprintln!("sm: {e}");
            Vec::new()
        }
    };
    match read(NET) {
        Ok(s) => net(&s),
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

// What loading a driver gave.
enum Loaded {
    Kernel(u32),
    User(Process),
}

fn drivers(src: &str) -> Vec<Process> {
    let tables = match sdk_toml::parse(src) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("sm: {DRIVERS}:{}: {}", e.line, e.msg);
            return Vec::new();
        }
    };
    let mut servers = Vec::new();
    for t in &tables {
        let Some(name) = t.name.strip_prefix("driver.") else {
            continue;
        };
        match driver(t) {
            Ok(Some(Loaded::Kernel(id))) => println!("sm: {name}: loaded, id {id}"),
            Ok(Some(Loaded::User(p))) => {
                println!("sm: {name}: started");
                servers.push(p);
            }
            Ok(None) => {}
            Err(e) => eprintln!("sm: {name}: {e}"),
        }
    }
    servers
}

// Loads the driver t describes; None if it is not for this boot.
fn driver(t: &Table) -> Result<Option<Loaded>, String> {
    // Phase 1 loaded these from boot.bnd.
    if t.get("boot").and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    if t.get("arch").is_some_and(|a| a.as_str() != Some(ARCH)) {
        return Ok(None);
    }
    let path = t.get("path").and_then(Value::as_str).ok_or("no path")?;
    let cfg = match t.get("cfg") {
        None => "",
        Some(v) => v.as_str().ok_or("cfg is not a string")?,
    };
    match t.get("ring").and_then(Value::as_str) {
        Some("kernel") => {}
        Some("user") => return user(t, path, cfg).map(|p| Some(Loaded::User(p))),
        _ => return Err(String::from("ring is not \"kernel\" or \"user\"")),
    }
    let mut ports = Vec::new();
    if let Some(v) = t.get("ports") {
        for p in v.as_array().ok_or("ports is not an array")? {
            let p = p.as_int().and_then(|n| u16::try_from(n).ok()).ok_or("bad port")?;
            ports.push(p);
        }
    }
    let f = sdk_std::open(path, OREAD).map_err(|e| format!("{path}: error {e}"))?;
    let id = sdk_std::load_driver(&f, cfg.as_bytes(), &ports).map_err(|e| format!("{path}: error {e}"))?;
    Ok(Some(Loaded::Kernel(id)))
}

// Starts Ring 3 driver t in a clean namespace (16A), which holds only
// \srv\, with only the capabilities it asks for (hw = true:
// MTOS_CAP_HW_ACCESS; mount = true: MTOS_CAP_MOUNT, to use other servers),
// its \srv\ name, device and cfg as arguments, and waits for it to post
// that name.
fn user(t: &Table, path: &str, cfg: &str) -> Result<Process, String> {
    let srv = t.get("srv").and_then(Value::as_str).ok_or("no srv")?;
    let mut args = vec![String::from(path), format!("srv={srv}")];
    if let Some(compat) = match_dt(t)? {
        args.extend(dt_args(compat)?);
    }
    args.extend(cfg.split_whitespace().map(String::from));
    let mut caps = 0;
    if t.get("hw").and_then(Value::as_bool) == Some(true) {
        caps |= MTOS_CAP_HW_ACCESS;
    }
    if t.get("mount").and_then(Value::as_bool) == Some(true) {
        caps |= MTOS_CAP_MOUNT;
    }
    let f = sdk_std::open(path, OREAD).map_err(|e| format!("{path}: error {e}"))?;
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let stdio = [sdk_std::stdin(), sdk_std::stdout(), sdk_std::stderr()];
    let p = Process::spawn(&f, &argv, stdio, MTOS_NS_CLEAN, caps).map_err(|e| format!("{path}: error {e}"))?;
    let name = format!("\\srv\\{srv}");
    for _ in 0..POST_WAITS {
        if sdk_std::walk(&name).is_ok() {
            return Ok(p);
        }
        if let Some(code) = p.wait_timeout(10_000_000).map_err(|e| format!("{path}: error {e}"))? {
            return Err(format!("{path}: exited {code}"));
        }
    }
    Err(format!("{name}: not posted"))
}

// The compatible in match = { dt = "<compatible>" }, if any.
fn match_dt(t: &Table) -> Result<Option<&str>, String> {
    let Some(m) = t.get("match") else {
        return Ok(None);
    };
    let Value::Table(kv) = m else {
        return Err(String::from("match is not a table"));
    };
    match kv.iter().find(|(k, _)| k == "dt") {
        Some((_, v)) => v.as_str().map(Some).ok_or_else(|| String::from("dt is not a string")),
        None => Ok(None),
    }
}

// reg= and irq= arguments for the first device in \dev\dt that is compat.
fn dt_args(compat: &str) -> Result<Vec<String>, String> {
    let d = sdk_std::open(DT, OREAD).and_then(|f| f.read_to_end()).map_err(|e| format!("{DT}: error {e}"))?;
    let mut at = 0;
    while at < d.len() {
        let (st, n) = Stat::decode(&d[at..]).map_err(|e| format!("{DT}: error {e}"))?;
        at += n;
        let dir = format!("{DT}\\{}", st.name());
        if !read(&format!("{dir}\\compatible"))?.lines().any(|c| c == compat) {
            continue;
        }
        let mut args = Vec::new();
        for l in read(&format!("{dir}\\reg"))?.lines() {
            let (a, len) = l.split_once(' ').ok_or_else(|| format!("{dir}\\reg: bad line"))?;
            args.push(format!("reg={a},{len}"));
        }
        for l in read(&format!("{dir}\\interrupts"))?.lines() {
            args.push(format!("irq={}", l.split(' ').next().unwrap_or("")));
        }
        let mac = read(&format!("{dir}\\mac"))?;
        if !mac.trim().is_empty() {
            args.push(format!("mac={}", mac.trim()));
        }
        return Ok(args);
    }
    Err(format!("no {compat} in {DT}"))
}

// Lines of interface settings, each written to \net\ipifc as it is.
fn net(src: &str) {
    for (n, line) in src.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Err(e) = sdk_std::open(IPIFC, OWRITE).and_then(|f| f.write_all(0, l.as_bytes())) {
            eprintln!("sm: {NET}:{}: error {e}", n + 1);
        }
    }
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
