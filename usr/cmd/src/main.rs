// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell, C:\MTOS\Programs\cmd.exe (mtos-design.md §11.2). Reads
//! lines from stdin, each a builtin (cd, dir, echo, exit, type) or
//! programs joined by |. Words are split at blanks; there is no quoting.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_CAP_ALL, MTOS_NS_COPY, MtStatus};
use base_proto::{QID_DIR, Stat};
use sdk_std::{Fid, OREAD, Process, eprintln, print, println};

sdk_std::exe!(main);

const BUILTINS: [&str; 5] = ["cd", "dir", "echo", "exit", "type"];

fn main() -> i32 {
    let mut buf = Vec::new();
    loop {
        print!("{}> ", sdk_std::cwd().unwrap_or_default());
        let Some(line) = line(&mut buf) else {
            return 0;
        };
        match run(&line) {
            Ok(Some(code)) => return code,
            Ok(None) => {}
            Err(e) => eprintln!("cmd: {e}"),
        }
    }
}

// The next line of stdin, buf holding what was read past it; None at the
// end.
fn line(buf: &mut Vec<u8>) -> Option<String> {
    let mut b = [0u8; 256];
    loop {
        if let Some(i) = buf.iter().position(|&c| c == b'\n') {
            let l = String::from_utf8_lossy(&buf[..i]).into_owned();
            buf.drain(..=i);
            return Some(l);
        }
        match sdk_std::read(sdk_std::stdin(), 0, &mut b) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&b[..n]),
            Err(e) => {
                eprintln!("cmd: stdin: error {e}");
                break;
            }
        }
    }
    if buf.is_empty() {
        return None;
    }
    let l = String::from_utf8_lossy(buf).into_owned();
    buf.clear();
    Some(l)
}

fn e(what: &str) -> impl FnOnce(MtStatus) -> String + '_ {
    move |s| format!("{what}: error {s}")
}

// Runs one line; Some(code) to exit with.
fn run(line: &str) -> Result<Option<i32>, String> {
    let stages: Vec<Vec<&str>> = line.split('|').map(|s| s.split_whitespace().collect()).collect();
    if stages.len() == 1 && stages[0].is_empty() {
        return Ok(None);
    }
    if stages.iter().any(|w| w.is_empty()) {
        return Err(String::from("empty command"));
    }
    if stages.len() > 1 {
        if let Some(w) = stages.iter().find(|w| BUILTINS.iter().any(|b| b.eq_ignore_ascii_case(w[0]))) {
            return Err(format!("{}: builtins cannot be piped", w[0]));
        }
        return pipeline(&stages).map(|_| None);
    }
    let w = &stages[0];
    match w[0].to_ascii_lowercase().as_str() {
        "cd" => cd(w)?,
        "dir" => dir(w)?,
        "echo" => println!("{}", w[1..].join(" ")),
        "exit" => return exit(w).map(Some),
        "type" => typ(w)?,
        _ => pipeline(&stages)?,
    }
    Ok(None)
}

fn cd(w: &[&str]) -> Result<(), String> {
    match w {
        [_] => println!("{}", sdk_std::cwd().map_err(e("cd"))?),
        [_, p] => sdk_std::set_cwd(p).map_err(e(p))?,
        _ => return Err(String::from("usage: cd [path]")),
    }
    Ok(())
}

fn dir(w: &[&str]) -> Result<(), String> {
    let cwd;
    let path = match w {
        [_] => {
            cwd = sdk_std::cwd().map_err(e("dir"))?;
            cwd.as_str()
        }
        [_, p] => p,
        _ => return Err(String::from("usage: dir [path]")),
    };
    let f = sdk_std::walk(path).map_err(e(path))?;
    if !f.is_dir() {
        let (st, _) = Stat::decode(&f.stat().map_err(e(path))?).map_err(e(path))?;
        entry(&st);
        return Ok(());
    }
    f.open(OREAD).map_err(e(path))?;
    let b = f.read_to_end().map_err(e(path))?;
    let mut p = &b[..];
    while !p.is_empty() {
        let (st, n) = Stat::decode(p).map_err(e(path))?;
        entry(&st);
        p = &p[n..];
    }
    Ok(())
}

fn entry(st: &Stat) {
    if st.qid.kind & QID_DIR != 0 {
        println!("     <DIR> {}", st.name());
    } else {
        println!("{:>10} {}", st.size, st.name());
    }
}

fn exit(w: &[&str]) -> Result<i32, String> {
    match w {
        [_] => Ok(0),
        [_, c] => c.parse().map_err(|_| format!("exit: bad code {c}")),
        _ => Err(String::from("usage: exit [code]")),
    }
}

fn typ(w: &[&str]) -> Result<(), String> {
    if w.len() < 2 {
        return Err(String::from("usage: type file..."));
    }
    let mut b = [0u8; 4096];
    for p in &w[1..] {
        let f = sdk_std::open(p, OREAD).map_err(e(p))?;
        let mut off = 0;
        loop {
            let n = f.read(off, &mut b).map_err(e(p))?;
            if n == 0 {
                break;
            }
            sdk_std::write_all(sdk_std::stdout(), 0, &b[..n]).map_err(e("stdout"))?;
            off += n as u64;
        }
    }
    Ok(())
}

// A bare name is looked up in \bin\ only, never the cwd (fsdir-design.md
// §4.3); one with \ or : in it is a path.
fn exe(name: &str) -> Result<Fid, String> {
    let path = if name.contains(['\\', ':']) { String::from(name) } else { format!("\\bin\\{name}") };
    sdk_std::open(&path, OREAD).map_err(e(name))
}

// Runs the stages, each one's stdout piped to the next one's stdin, and
// waits for them all.
fn pipeline(stages: &[Vec<&str>]) -> Result<(), String> {
    let exes = stages.iter().map(|w| exe(w[0])).collect::<Result<Vec<Fid>, String>>()?;
    let pipes = (1..stages.len()).map(|_| sdk_std::pipe()).collect::<Result<Vec<(Fid, Fid)>, MtStatus>>().map_err(e("pipe"))?;
    let mut procs = Vec::new();
    let mut err = Ok(());
    for (i, w) in stages.iter().enumerate() {
        let stdin = if i == 0 { sdk_std::stdin() } else { pipes[i - 1].1.raw() };
        let stdout = if i + 1 == stages.len() { sdk_std::stdout() } else { pipes[i].0.raw() };
        match Process::spawn(&exes[i], w, [stdin, stdout, sdk_std::stderr()], MTOS_NS_COPY, MTOS_CAP_ALL) {
            Ok(p) => procs.push((w[0], p)),
            Err(s) => {
                err = Err(e(w[0])(s));
                break;
            }
        }
    }
    // The children have their own fids for the ends: ours must go for
    // them to see end of file.
    drop(pipes);
    for (name, p) in procs {
        if let Err(s) = p.wait() {
            eprintln!("cmd: {}", e(name)(s));
        }
    }
    err
}
