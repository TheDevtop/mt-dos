// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Directory entries: 8.3 names, VFAT long names, MtOS name rules and FAT
//! timestamps.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_INVALID_ARG, MtStatus};
use base_proto::STAT_NAME_MAX;

use crate::vol::{SECTOR, le16, le32};

pub const ATTR_RO: u8 = 0x01;
pub const ATTR_HIDDEN: u8 = 0x02;
pub const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME: u8 = 0x08;
pub const ATTR_DIR: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
pub const FREE: u8 = 0xE5;

/// Where a 32-byte entry sits on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loc {
    pub lba: u64,
    pub off: usize,
}

pub struct Ent {
    pub name: String,
    pub sfn: [u8; 11],
    pub attr: u8,
    pub first: u32,
    pub size: u32,
    pub time: u16,
    pub date: u16,
    /// Its long-name entries, then the 8.3 entry.
    pub slots: Vec<Loc>,
}

/// Cluster, size and time fields of an 8.3 entry.
pub fn fields(e: &[u8]) -> (u32, u32, u16, u16) {
    let first = (le16(e, 20) as u32) << 16 | le16(e, 26) as u32;
    (first, le32(e, 28), le16(e, 22), le16(e, 24))
}

fn checksum(sfn: &[u8; 11]) -> u8 {
    sfn.iter().fold(0u8, |s, &b| (s >> 1 | s << 7).wrapping_add(b))
}

// An 8.3 name as shown: case from the NT case bits, no padding.
fn short_name(e: &[u8]) -> String {
    let part = |b: &[u8], lower: bool| -> String {
        let s: String = b.iter().map(|&c| if c == 0x05 { 0xE5 } else { c }).map(char::from).collect();
        let s = String::from(s.trim_end_matches(' '));
        if lower { s.to_ascii_lowercase() } else { s }
    };
    let mut n = part(&e[0..8], e[12] & 0x08 != 0);
    let ext = part(&e[8..11], e[12] & 0x10 != 0);
    if !ext.is_empty() {
        n.push('.');
        n.push_str(&ext);
    }
    n
}

/// The live entries of a directory, given whole with its sectors'
/// addresses; "." and ".." and the volume label are left out.
pub fn parse(raw: &[u8], lbas: &[u64]) -> Vec<Ent> {
    let mut v = Vec::new();
    // The long name being gathered: its units, checksum, next order
    // expected, and slots.
    let mut lfn: Vec<u16> = Vec::new();
    let (mut sum, mut want) = (0u8, 0u8);
    let mut slots = Vec::new();
    for (i, e) in raw.chunks_exact(32).enumerate() {
        let loc = Loc { lba: lbas[i * 32 / SECTOR], off: i * 32 % SECTOR };
        if e[0] == 0 {
            break;
        }
        if e[0] == FREE {
            want = 0;
            continue;
        }
        if e[11] & 0x3F == ATTR_LFN {
            let ord = e[0] & 0x1F;
            if e[0] & 0x40 != 0 && ord > 0 && ord <= 20 {
                lfn = vec![0xFFFF; ord as usize * 13];
                (sum, want) = (e[13], ord);
                slots.clear();
            }
            if want == 0 || ord != want || e[13] != sum {
                want = 0;
                continue;
            }
            let units = e[1..11].chunks(2).chain(e[14..26].chunks(2)).chain(e[28..32].chunks(2));
            for (k, u) in units.enumerate() {
                lfn[(ord as usize - 1) * 13 + k] = u16::from_le_bytes([u[0], u[1]]);
            }
            slots.push(loc);
            want -= 1;
            // 0 now means complete, so the 8.3 entry must come next.
            if want == 0 {
                want = u8::MAX;
            }
            continue;
        }
        let long = want == u8::MAX;
        want = 0;
        if e[11] & ATTR_VOLUME != 0 || e[0] == b'.' {
            continue;
        }
        let mut sfn = [0u8; 11];
        sfn.copy_from_slice(&e[..11]);
        let name = if long && checksum(&sfn) == sum {
            let end = lfn.iter().position(|&u| u == 0 || u == 0xFFFF).unwrap_or(lfn.len());
            char::decode_utf16(lfn[..end].iter().copied()).map(|c| c.unwrap_or('?')).collect()
        } else {
            slots.clear();
            short_name(e)
        };
        let (first, size, time, date) = fields(e);
        slots.push(loc);
        v.push(Ent { name, sfn, attr: e[11], first, size, time, date, slots: core::mem::take(&mut slots) });
    }
    v
}

fn sfn_char(c: u8) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || b"!#$%&'()-@^_`{}~".contains(&c)
}

/// name as an 8.3 entry name, if it is one exactly (upper case, no long
/// name needed).
pub fn sfn_of(name: &str) -> Option<[u8; 11]> {
    let (base, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let ok = |s: &str, max: usize| s.len() <= max && s.bytes().all(sfn_char);
    if base.is_empty() || !ok(base, 8) || !ok(ext, 3) || name.ends_with('.') {
        return None;
    }
    let mut s = [b' '; 11];
    s[..base.len()].copy_from_slice(base.as_bytes());
    s[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Some(s)
}

/// A free 8.3 alias for name: BASE~N.EXT.
pub fn alias(name: &str, taken: impl Fn(&[u8; 11]) -> bool) -> [u8; 11] {
    let clean = |s: &str| -> Vec<u8> {
        s.chars()
            .filter(|&c| c != '.' && c != ' ')
            .map(|c| c.to_ascii_uppercase())
            .map(|c| if c.is_ascii() && sfn_char(c as u8) { c as u8 } else { b'_' })
            .collect()
    };
    let (base, ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (clean(b), clean(e)),
        _ => (clean(name), Vec::new()),
    };
    let base = if base.is_empty() { vec![b'_'] } else { base };
    for n in 1..1_000_000u32 {
        let tail = alloc::format!("~{n}");
        let keep = base.len().min(8 - tail.len());
        let mut s = [b' '; 11];
        s[..keep].copy_from_slice(&base[..keep]);
        s[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
        let e = ext.len().min(3);
        s[8..8 + e].copy_from_slice(&ext[..e]);
        if !taken(&s) {
            return s;
        }
    }
    [b'_'; 11]
}

/// The entries for name: its long-name entries, last part first, then
/// the 8.3 entry.
pub fn entries(name: &str, sfn: &[u8; 11], long: bool, attr: u8, first: u32, time: u16, date: u16) -> Vec<[u8; 32]> {
    let mut v = Vec::new();
    if long {
        let mut u: Vec<u16> = name.encode_utf16().collect();
        let n = u.len().div_ceil(13);
        if u.len() < n * 13 {
            u.push(0);
        }
        u.resize(n * 13, 0xFFFF);
        let sum = checksum(sfn);
        for k in (1..=n).rev() {
            let mut e = [0u8; 32];
            e[0] = k as u8 | if k == n { 0x40 } else { 0 };
            e[11] = ATTR_LFN;
            e[13] = sum;
            let part = &u[(k - 1) * 13..k * 13];
            let at = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
            for (o, c) in at.iter().zip(part) {
                e[*o..*o + 2].copy_from_slice(&c.to_le_bytes());
            }
            v.push(e);
        }
    }
    v.push(short_entry(sfn, attr, first, time, date));
    v
}

pub fn short_entry(sfn: &[u8; 11], attr: u8, first: u32, time: u16, date: u16) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(sfn);
    e[11] = attr;
    for o in [14, 22] {
        e[o..o + 2].copy_from_slice(&time.to_le_bytes());
    }
    for o in [16, 18, 24] {
        e[o..o + 2].copy_from_slice(&date.to_le_bytes());
    }
    e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
    e
}

/// A name a new file may have: no reserved MtOS device name, no character
/// MtOS forbids, no trailing dot or space.
pub fn check_name(name: &str) -> Result<(), MtStatus> {
    let bad = name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > STAT_NAME_MAX
        || name.encode_utf16().count() > 255
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.chars().any(|c| (c as u32) < 0x20 || "\"*/:<>?\\|".contains(c));
    let base = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let device = ["CON", "PRN", "AUX", "NUL"].iter().any(|d| base.eq_ignore_ascii_case(d))
        || (base.len() == 4
            && base.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"))
            && matches!(base.as_bytes()[3], b'1'..=b'9'));
    if bad || device {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    Ok(())
}

// Days since 1970-01-01 of a civil date, and back (H. Hinnant's algorithms).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

/// FAT (time, date) of unix time ns, clamped to 1980..=2107.
pub fn fat_time(ns: u64) -> (u16, u16) {
    let s = (ns / 1_000_000_000) as i64;
    let (y, m, d) = civil_from_days(s.div_euclid(86_400));
    let t = s.rem_euclid(86_400);
    if y < 1980 {
        return (0, 1 << 5 | 1);
    }
    if y > 2107 {
        return (23 << 11 | 59 << 5 | 29, 127 << 9 | 12 << 5 | 31);
    }
    let time = (t / 3600) << 11 | (t % 3600 / 60) << 5 | (t % 60) / 2;
    let date = (y - 1980) << 9 | m << 5 | d;
    (time as u16, date as u16)
}

/// Unix time ns of a FAT (time, date).
pub fn unix_ns(time: u16, date: u16) -> u64 {
    let (y, m, d) = (1980 + (date >> 9) as i64, ((date >> 5) & 15).max(1) as i64, (date & 31).max(1) as i64);
    let s = days_from_civil(y, m, d) * 86_400 + (time >> 11) as i64 * 3600 + ((time >> 5) & 63) as i64 * 60 + (time & 31) as i64 * 2;
    s.max(0) as u64 * 1_000_000_000
}
