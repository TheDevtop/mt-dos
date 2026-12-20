// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The writing half of cmd.exe's pipe test, a.exe | b.exe.

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

use sdk_std::println;

sdk_std::exe!(main);

fn main() -> i32 {
    println!("hello, pipe");
    println!("second line");
    0
}
