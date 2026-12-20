// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Steps 1-3 of path resolution (mtoskrnl-design.md §5.3): root prefix,
//! trailing separator, lexical normalisation. No server is consulted.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_INVALID_ARG, MtStatus};
use base_proto::STAT_NAME_MAX;

use crate::{ProcessIoState, RootPrefix, SEP};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub root: RootPrefix,
    /// Original case, for Twalk.
    pub segments: Vec<String>,
    pub expect_dir: bool,
}

pub fn parse(s: &str, io: &ProcessIoState) -> Result<Path, MtStatus> {
    if s.is_empty() || s.contains(['\0', '/']) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let b = s.as_bytes();
    let (root, mut segments, rest) = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let d = b[0].to_ascii_uppercase();
        if b.len() >= 3 && b[2] == SEP as u8 {
            (RootPrefix::Drive(d), Vec::new(), &s[3..])
        } else {
            let seed = io.drive_cwds[(d - b'A') as usize].clone().unwrap_or_default();
            (RootPrefix::Drive(d), seed, &s[2..])
        }
    } else if let Some(rest) = s.strip_prefix(SEP) {
        (RootPrefix::System, Vec::new(), rest)
    } else {
        (io.cwd.root, io.cwd.segments.clone(), s)
    };
    for seg in rest.split(SEP) {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            _ if seg.len() > STAT_NAME_MAX => return Err(MTOS_ERR_INVALID_ARG),
            _ => segments.push(seg.to_string()),
        }
    }
    Ok(Path { root, segments, expect_dir: s.ends_with(SEP) })
}

/// Mount-table keys fold ASCII case (2A); servers see the original case.
pub fn fold(segments: &[String]) -> Vec<String> {
    segments.iter().map(|s| s.to_ascii_lowercase()).collect()
}
