// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The child's DosStartupInfo: a deep copy laid out in its own address
//! space, every pointer rebased to the child.

use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{DOS_API_VERSION, DOS_ERR_INVALID_ARG, DOS_PROT_READ, DOS_PROT_WRITE, DosStartupInfo, DosStatus, DosStr};
use doskrnl_mm::{AddressSpace, Section};
use doskrnl_ns::DosFid;

pub const ARGC_MAX: usize = 1024;
pub const STARTUP_MAX: usize = 1024 * 1024;

/// What the parent passed, already copied into the kernel.
pub struct Startup {
    pub flags: u32,
    pub argv: Vec<Vec<u8>>,
    pub cwd: String,
    /// stdin, stdout, stderr in the parent's namespace, or DOS_INVALID_FID.
    pub std: [DosFid; 3],
}

const INFO: usize = size_of::<DosStartupInfo>();
const STR: usize = size_of::<DosStr>();

fn put(b: &mut Vec<u8>, v: &[u8]) {
    b.extend_from_slice(v);
}

/// Maps the startup info read-only into space and returns its address.
pub fn write(space: &AddressSpace, s: &Startup, std: [DosFid; 3], cwd: &str, caps: u32) -> Result<usize, DosStatus> {
    let strings: usize = s.argv.iter().map(Vec::len).sum::<usize>() + cwd.len();
    let total = INFO + s.argv.len() * STR + strings;
    if s.argv.len() > ARGC_MAX || total > STARTUP_MAX {
        return Err(DOS_ERR_INVALID_ARG);
    }
    let sec = Section::anon(total as u64, DOS_PROT_READ | DOS_PROT_WRITE)?;
    let va = space.map(&sec, 0, total, DOS_PROT_READ, None)?;

    let argv = va + INFO;
    let mut text = argv + s.argv.len() * STR;
    let mut b = Vec::with_capacity(total);
    for v in [DOS_API_VERSION, s.flags, std[0], std[1], std[2], s.argv.len() as u32] {
        put(&mut b, &v.to_le_bytes());
    }
    put(&mut b, &(argv as u64).to_le_bytes());
    let cwd_at = text + strings - cwd.len();
    put(&mut b, &(cwd_at as u64).to_le_bytes());
    put(&mut b, &(cwd.len() as u64).to_le_bytes());
    put(&mut b, &caps.to_le_bytes());
    put(&mut b, &0u32.to_le_bytes());
    for a in &s.argv {
        put(&mut b, &(text as u64).to_le_bytes());
        put(&mut b, &(a.len() as u64).to_le_bytes());
        text += a.len();
    }
    for a in &s.argv {
        put(&mut b, a);
    }
    put(&mut b, cwd.as_bytes());
    space.write(va, &b)?;
    Ok(va)
}
