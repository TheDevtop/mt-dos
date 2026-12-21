// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs sdk-std against the real system for xtask test-qemu: ldrtest
//! starts it, and it says on stdout how it went. With the argument
//! "child" it only exits 7, for its own spawn check.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_CAP_ALL, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MTOS_NS_COPY, MtStatus};
use sdk_std::{ORDWR, OREAD, Process, QID_FILE, println};

sdk_std::exe!(main);

fn main() -> i32 {
    let args: Vec<&str> = sdk_std::args().collect();
    if args.get(1) == Some(&"child") {
        return 7;
    }
    match run(&args) {
        Ok(()) => {
            println!("stdtest: ok");
            0
        }
        Err(e) => {
            println!("stdtest: {e}");
            1
        }
    }
}

fn check(what: &str, ok: bool) -> Result<(), String> {
    if ok { Ok(()) } else { Err(format!("{what} failed")) }
}

fn e(what: &'static str) -> impl Fn(MtStatus) -> String {
    move |s| format!("{what}: error {s}")
}

fn run(args: &[&str]) -> Result<(), String> {
    check("args", args.len() == 1 && args[0].ends_with("stdtest.exe"))?;

    let readme = sdk_std::open("C:\\README.TXT", OREAD).map_err(e("open"))?;
    check("read", readme.read_to_end().map_err(e("read"))? == b"Welcome to MTOS.\n")?;
    check("stat", !readme.stat().map_err(e("stat"))?.is_empty())?;
    drop(readme);

    let home = sdk_std::walk("C:\\Home").map_err(e("walk"))?;
    check("dir", home.is_dir())?;
    let f = home.create("stdtest.txt", ORDWR, QID_FILE).map_err(e("create"))?;
    f.write_all(0, b"abc").map_err(e("write"))?;
    check("read back", f.read_to_end().map_err(e("read back"))? == b"abc")?;
    f.remove().map_err(e("remove"))?;
    check("removed", sdk_std::walk("C:\\Home\\stdtest.txt").err() == Some(MTOS_ERR_NOT_FOUND))?;

    sdk_std::set_cwd("C:\\MTOS").map_err(e("set_cwd"))?;
    check("cwd", sdk_std::cwd().map_err(e("cwd"))? == "C:\\MTOS")?;
    let exe = sdk_std::open("Programs\\stdtest.exe", OREAD).map_err(e("relative open"))?;

    let (a, b) = sdk_std::pipe().map_err(e("pipe"))?;
    a.write_all(0, b"ping").map_err(e("pipe write"))?;
    let mut buf = [0u8; 8];
    let n = b.read(0, &mut buf).map_err(e("pipe read"))?;
    check("pipe", &buf[..n] == b"ping")?;

    let stdio = [sdk_std::stdin(), sdk_std::stdout(), sdk_std::stderr()];
    let p = Process::spawn(&exe, &["stdtest.exe", "child"], stdio, MTOS_NS_COPY, MTOS_CAP_ALL).map_err(e("spawn"))?;
    check("wait", p.wait().map_err(e("wait"))? == 7)?;

    let v: Vec<u32> = (0..1000).collect();
    check("heap", v.iter().sum::<u32>() == 499_500)?;
    let (mono, _) = sdk_std::time().map_err(e("time"))?;
    check("time", mono > 0)?;
    // A CPU without an entropy source (a Cortex-A72 has no RNDR) says so.
    let mut r = [0u8; 16];
    match sdk_std::random(&mut r) {
        Ok(_) | Err(MTOS_ERR_UNSUPPORTED) => {}
        Err(x) => return Err(e("random")(x)),
    }
    Ok(())
}
