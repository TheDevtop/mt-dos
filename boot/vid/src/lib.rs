// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Early framebuffer text console. Scrolls by clearing and wrapping to the
//! top, so it never reads back from framebuffer memory.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_bootabi::{BootFramebuffer, BootPixelFormat};

// CP437 glyphs, 16 rows of one byte each, MSB leftmost. CC BY-SA 4.0; see
// FONT-LICENSE.
static FONT: &[u8; 4096] = include_bytes!("font.bin");
const GW: u32 = 8;
const GH: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

pub const FG: Rgb = Rgb(0xAA, 0xAA, 0xAA);
pub const BG: Rgb = Rgb(0, 0, 0);
pub const ERR_FG: Rgb = Rgb(0xFF, 0xFF, 0xFF);
pub const ERR_BG: Rgb = Rgb(0xAA, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VidError {
    /// Not a 32-bpp format this console can draw.
    Format,
    /// Geometry does not fit in the framebuffer size.
    Geometry,
}

pub struct Console {
    base: *mut u8,
    fb: BootFramebuffer,
    cols: u32,
    rows: u32,
    x: u32,
    y: u32,
    fg: Rgb,
    bg: Rgb,
}

// Scale an 8-bit channel into the bits of mask.
fn chan(c: u8, mask: u32) -> u32 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).trailing_ones().min(8);
    ((c as u32) >> (8 - bits)) << shift
}

impl Console {
    /// # Safety
    /// base must point to fb.size bytes of mapped framebuffer memory that
    /// nothing else writes while the console exists.
    pub unsafe fn new(base: *mut u8, fb: &BootFramebuffer) -> Result<Console, VidError> {
        let ok = [BootPixelFormat::Rgbx8888, BootPixelFormat::Bgrx8888, BootPixelFormat::Bitmask]
            .iter()
            .any(|&f| f as u32 == fb.pixel_format);
        if !ok || base.is_null() {
            return Err(VidError::Format);
        }
        if fb.pixel_format == BootPixelFormat::Bitmask as u32 && (fb.red_mask | fb.green_mask | fb.blue_mask) == 0 {
            return Err(VidError::Format);
        }
        let need = (fb.stride_pixels as u64)
            .checked_mul(fb.height as u64)
            .and_then(|n| n.checked_mul(4))
            .ok_or(VidError::Geometry)?;
        if fb.width > fb.stride_pixels || need > fb.size || fb.width < GW || fb.height < GH {
            return Err(VidError::Geometry);
        }
        let mut c = Console { base, fb: *fb, cols: fb.width / GW, rows: fb.height / GH, x: 0, y: 0, fg: FG, bg: BG };
        c.clear();
        Ok(c)
    }

    pub fn set_colors(&mut self, fg: Rgb, bg: Rgb) {
        self.fg = fg;
        self.bg = bg;
    }

    fn pixel(&self, c: Rgb) -> u32 {
        let fb = &self.fb;
        match fb.pixel_format {
            f if f == BootPixelFormat::Rgbx8888 as u32 => c.0 as u32 | (c.1 as u32) << 8 | (c.2 as u32) << 16,
            f if f == BootPixelFormat::Bgrx8888 as u32 => c.2 as u32 | (c.1 as u32) << 8 | (c.0 as u32) << 16,
            _ => chan(c.0, fb.red_mask) | chan(c.1, fb.green_mask) | chan(c.2, fb.blue_mask),
        }
    }

    fn put(&mut self, x: u32, y: u32, v: u32) {
        let off = (y as u64)
            .checked_mul(self.fb.stride_pixels as u64)
            .and_then(|n| n.checked_add(x as u64))
            .and_then(|n| n.checked_mul(4));
        let Some(off) = off.filter(|&o| o + 4 <= self.fb.size) else {
            return;
        };
        // SAFETY: off + 4 <= fb.size, and base covers fb.size bytes
        // (constructor contract); pixels are 4-byte aligned in a 32-bpp
        // framebuffer.
        unsafe { (self.base.add(off as usize) as *mut u32).write_volatile(v) };
    }

    pub fn clear(&mut self) {
        let v = self.pixel(self.bg);
        for y in 0..self.fb.height {
            for x in 0..self.fb.width {
                self.put(x, y, v);
            }
        }
        self.x = 0;
        self.y = 0;
    }

    fn glyph(&mut self, ch: u8) {
        let (fg, bg) = (self.pixel(self.fg), self.pixel(self.bg));
        let g = &FONT[ch as usize * 16..ch as usize * 16 + 16];
        for (r, &bits) in g.iter().enumerate() {
            for i in 0..GW {
                let v = if bits & 0x80 >> i != 0 { fg } else { bg };
                self.put(self.x * GW + i, self.y * GH + r as u32, v);
            }
        }
    }

    fn newline(&mut self) {
        self.x = 0;
        self.y += 1;
        if self.y == self.rows {
            self.clear();
        }
    }

    pub fn write_byte(&mut self, b: u8) {
        match b {
            b'\n' => self.newline(),
            b'\r' => self.x = 0,
            _ => {
                self.glyph(b);
                self.x += 1;
                if self.x == self.cols {
                    self.newline();
                }
            }
        }
    }

    /// Writes s, showing anything outside printable ASCII as '?'.
    pub fn write_str(&mut self, s: &str) {
        for c in s.chars() {
            let b = if c == '\n' || c == '\r' || (' '..='~').contains(&c) { c as u8 } else { b'?' };
            self.write_byte(b);
        }
    }

    /// Clears the screen to the error colors and prints msg at the top.
    pub fn fatal(&mut self, msg: &str) {
        self.set_colors(ERR_FG, ERR_BG);
        self.clear();
        self.write_str(msg);
    }
}

impl core::fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        Console::write_str(self, s);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_scaling() {
        assert_eq!(chan(0xFF, 0x00FF_0000), 0x00FF_0000);
        assert_eq!(chan(0xFF, 0xF800), 0xF800);
        assert_eq!(chan(0x80, 0x001F), 0x10);
        assert_eq!(chan(0xAA, 0), 0);
    }

    fn fb(w: u32, h: u32, fmt: BootPixelFormat) -> BootFramebuffer {
        BootFramebuffer {
            phys_base: 0,
            size: (w * h * 4) as u64,
            width: w,
            height: h,
            stride_pixels: w,
            pixel_format: fmt as u32,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
            reserved_mask: 0,
        }
    }

    #[test]
    fn draws_and_wraps() {
        let mut mem = [0u32; 16 * 32];
        let f = fb(16, 32, BootPixelFormat::Bgrx8888);
        // SAFETY: mem covers f.size bytes and outlives c.
        let mut c = unsafe { Console::new(mem.as_mut_ptr().cast(), &f) }.unwrap();
        c.write_str("A");
        // Row 6 of 'A' is "##...##.": first pixel lit in BGRX grey.
        assert_eq!(mem[6 * 16], 0x00AA_AAAA);
        assert_eq!(mem[6 * 16 + 2], 0);
        // Two rows of two columns; the fifth glyph wraps to a cleared screen.
        c.write_str("BCDE");
        assert_eq!((c.x, c.y), (1, 0));
    }

    #[test]
    fn rejects() {
        let mut mem = [0u32; 64];
        let mut f = fb(16, 32, BootPixelFormat::None);
        // SAFETY: never dereferenced: every case is rejected before drawing.
        unsafe {
            assert_eq!(Console::new(mem.as_mut_ptr().cast(), &f).err(), Some(VidError::Format));
            f.pixel_format = BootPixelFormat::Bitmask as u32;
            assert_eq!(Console::new(mem.as_mut_ptr().cast(), &f).err(), Some(VidError::Format));
            f.pixel_format = BootPixelFormat::Rgbx8888 as u32;
            f.size = 16;
            assert_eq!(Console::new(mem.as_mut_ptr().cast(), &f).err(), Some(VidError::Geometry));
            f.size = u64::MAX;
            f.stride_pixels = 8;
            assert_eq!(Console::new(mem.as_mut_ptr().cast(), &f).err(), Some(VidError::Geometry));
        }
    }
}
