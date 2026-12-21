// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! dial.exe proto!host!port: a connection through \net\ (cs, then the
//! protocol's clone and ctl): sends all of stdin, then copies what comes
//! back to stdout until the far end closes.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use sdk_std::{ORDWR, eprintln};

sdk_std::exe!(main);

fn main() -> i32 {
    let args: Vec<&str> = sdk_std::args().skip(1).collect();
    let [addr] = args[..] else {
        eprintln!("usage: dial.exe proto!host!port");
        return 2;
    };
    match dial(addr) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("dial.exe: {e}");
            1
        }
    }
}

fn text(f: &sdk_std::Fid, what: &str) -> Result<String, String> {
    let mut b = [0u8; 128];
    let n = f.read(0, &mut b).map_err(|e| format!("{what}: error {e}"))?;
    Ok(String::from_utf8_lossy(&b[..n]).trim().to_string())
}

fn dial(addr: &str) -> Result<(), String> {
    let e = |what: &str| {
        let what = what.to_string();
        move |s| format!("{what}: error {s}")
    };
    // cs answers `\net\tcp\clone 10.0.2.2!7`.
    let cs = sdk_std::open("\\net\\cs", ORDWR).map_err(e("\\net\\cs"))?;
    cs.write_all(0, addr.as_bytes()).map_err(e(addr))?;
    let answer = text(&cs, "\\net\\cs")?;
    let (clone, dest) = answer.split_once(' ').ok_or_else(|| format!("\\net\\cs: bad answer {answer}"))?;
    let ctl = sdk_std::open(clone, ORDWR).map_err(e(clone))?;
    let n = text(&ctl, clone)?;
    ctl.write_all(0, format!("connect {dest}").as_bytes()).map_err(e(addr))?;
    let path = format!("{}{n}\\data", clone.trim_end_matches("clone"));
    let data = sdk_std::open(&path, ORDWR).map_err(e(&path))?;

    let mut msg = Vec::new();
    let mut b = [0u8; 4096];
    loop {
        match sdk_std::read(sdk_std::stdin(), 0, &mut b).map_err(e("stdin"))? {
            0 => break,
            k => msg.extend_from_slice(&b[..k]),
        }
    }
    data.write_all(0, &msg).map_err(e(&path))?;
    loop {
        match data.read(0, &mut b).map_err(e(&path))? {
            0 => return Ok(()),
            k => sdk_std::write_all(sdk_std::stdout(), 0, &b[..k]).map_err(e("stdout"))?,
        }
    }
}
