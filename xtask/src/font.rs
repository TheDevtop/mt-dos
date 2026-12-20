// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Converts the 8x16 Windows .FON in boot/vid into the raw 256 x 16 byte
//! glyph table that boot-vid and mtoskrnl-hal embed.

use std::fs;
use std::path::Path;

const RT_FONT: u16 = 0x8008;

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    let s = b.get(o..o + 2).ok_or("truncated font")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

// The first RT_FONT resource of an NE executable.
fn fnt(b: &[u8]) -> Result<&[u8], String> {
    if b.get(..2) != Some(b"MZ") {
        return Err("not an MZ executable".into());
    }
    let ne = u16_at(b, 0x3c)? as usize;
    if b.get(ne..ne + 2) != Some(b"NE") {
        return Err("not an NE executable".into());
    }
    let mut p = ne + u16_at(b, ne + 0x24)? as usize;
    let shift = u16_at(b, p)?;
    p += 2;
    loop {
        let kind = u16_at(b, p)?;
        if kind == 0 {
            return Err("no font resource".into());
        }
        let n = u16_at(b, p + 2)? as usize;
        p += 8;
        if kind == RT_FONT {
            let off = (u16_at(b, p)? as usize) << shift;
            let len = (u16_at(b, p + 2)? as usize) << shift;
            return b.get(off..off + len).ok_or_else(|| "font resource out of range".into());
        }
        p += 12 * n;
    }
}

pub fn run(root: &Path) -> Result<(), String> {
    let src = root.join("boot/vid/Bm437_IBM_PGC.FON");
    let b = fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
    let f = fnt(&b)?;
    if u16_at(f, 0)? != 0x200 {
        return Err("only FNT version 2.0 is supported".into());
    }
    let (w, h) = (u16_at(f, 0x56)?, u16_at(f, 0x58)?);
    let (first, last) = (f[0x5f] as usize, f[0x60] as usize);
    if w != 8 || h != 16 || first != 0 || last != 255 {
        return Err(format!("want an 8x16 font covering 0-255, got {w}x{h} {first}-{last}"));
    }
    let mut out = Vec::with_capacity(256 * 16);
    for c in 0..256 {
        let e = 0x76 + 4 * c;
        let off = u16_at(f, e + 2)? as usize;
        // Width 8 means one byte column of h rows.
        out.extend_from_slice(f.get(off..off + 16).ok_or("glyph out of range")?);
    }
    for d in ["boot/vid/src/font.bin", "mtoskrnl/hal/src/font.bin"] {
        let dst = root.join(d);
        fs::write(&dst, &out).map_err(|e| format!("{}: {e}", dst.display()))?;
        println!("font: wrote {}", dst.display());
    }
    Ok(())
}
