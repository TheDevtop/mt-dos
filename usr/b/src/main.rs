// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The reading half of cmd.exe's pipe test, a.exe | b.exe: copies stdin
//! to stdout uppercased, then says how many bytes there were.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use sdk_std::{eprintln, println};

sdk_std::exe!(main);

fn main() -> i32 {
    let mut b = [0u8; 256];
    let mut total = 0;
    loop {
        let n = match sdk_std::read(sdk_std::stdin(), 0, &mut b) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                eprintln!("b.exe: stdin: error {e}");
                return 1;
            }
        };
        b[..n].make_ascii_uppercase();
        if let Err(e) = sdk_std::write_all(sdk_std::stdout(), 0, &b[..n]) {
            eprintln!("b.exe: stdout: error {e}");
            return 1;
        }
        total += n;
    }
    println!("b.exe: {total} bytes");
    0
}
