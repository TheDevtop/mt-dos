// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The framebuffer text console: boot-vid's drawing, plus a copy of the
//! text on screen, so it scrolls by redrawing instead of reading back
//! framebuffer memory.

use base_bootabi::{BootFramebuffer, BootPixelFormat};

// CP437 glyphs, 16 rows of one byte each, MSB leftmost. CC BY-SA 4.0; see
// FONT-LICENSE.
static FONT: &[u8; 4096] = include_bytes!("font.bin");
const GW: u32 = 8;
const GH: u32 = 16;
// A 1920x1080 screen's cells; a larger screen shows its top-left part.
const MAX_COLS: u32 = 240;
const MAX_ROWS: u32 = 67;

pub struct Screen {
    base: usize,
    fb: BootFramebuffer,
    cols: u32,
    rows: u32,
    x: u32,
    y: u32,
    fg: u32,
    bg: u32,
    text: [u8; (MAX_COLS * MAX_ROWS) as usize],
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

fn pixel(fb: &BootFramebuffer, r: u8, g: u8, b: u8) -> u32 {
    match fb.pixel_format {
        f if f == BootPixelFormat::Rgbx8888 as u32 => r as u32 | (g as u32) << 8 | (b as u32) << 16,
        f if f == BootPixelFormat::Bgrx8888 as u32 => b as u32 | (g as u32) << 8 | (r as u32) << 16,
        _ => chan(r, fb.red_mask) | chan(g, fb.green_mask) | chan(b, fb.blue_mask),
    }
}

impl Screen {
    /// None if fb is not a 32-bpp framebuffer this console can draw.
    ///
    /// # Safety
    /// base must be the address of fb.size bytes of mapped framebuffer
    /// memory that nothing else writes while the screen exists.
    pub unsafe fn new(base: usize, fb: &BootFramebuffer) -> Option<Screen> {
        let ok = [BootPixelFormat::Rgbx8888, BootPixelFormat::Bgrx8888, BootPixelFormat::Bitmask]
            .iter()
            .any(|&f| f as u32 == fb.pixel_format);
        if !ok || base == 0 {
            return None;
        }
        if fb.pixel_format == BootPixelFormat::Bitmask as u32 && (fb.red_mask | fb.green_mask | fb.blue_mask) == 0 {
            return None;
        }
        let need = (fb.stride_pixels as u64).checked_mul(fb.height as u64).and_then(|n| n.checked_mul(4))?;
        if fb.width > fb.stride_pixels || need > fb.size || fb.width < GW || fb.height < GH {
            return None;
        }
        let mut s = Screen {
            base,
            fb: *fb,
            cols: (fb.width / GW).min(MAX_COLS),
            rows: (fb.height / GH).min(MAX_ROWS),
            x: 0,
            y: 0,
            fg: pixel(fb, 0xAA, 0xAA, 0xAA),
            bg: pixel(fb, 0, 0, 0),
            text: [b' '; (MAX_COLS * MAX_ROWS) as usize],
        };
        s.clear();
        Some(s)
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
        unsafe { ((self.base + off as usize) as *mut u32).write_volatile(v) };
    }

    fn clear(&mut self) {
        for y in 0..self.fb.height {
            for x in 0..self.fb.width {
                self.put(x, y, self.bg);
            }
        }
    }

    fn glyph(&mut self, cx: u32, cy: u32, ch: u8) {
        let g = &FONT[ch as usize * 16..ch as usize * 16 + 16];
        for (r, &bits) in g.iter().enumerate() {
            for i in 0..GW {
                let v = if bits & 0x80 >> i != 0 { self.fg } else { self.bg };
                self.put(cx * GW + i, cy * GH + r as u32, v);
            }
        }
    }

    fn newline(&mut self) {
        self.x = 0;
        if self.y + 1 < self.rows {
            self.y += 1;
            return;
        }
        let (w, n) = (self.cols as usize, (self.cols * self.rows) as usize);
        self.text.copy_within(w..n, 0);
        self.text[n - w..n].fill(b' ');
        for cy in 0..self.rows {
            for cx in 0..self.cols {
                self.glyph(cx, cy, self.text[(cy * self.cols + cx) as usize]);
            }
        }
    }

    fn char(&mut self, ch: u8) {
        self.text[(self.y * self.cols + self.x) as usize] = ch;
        self.glyph(self.x, self.y, ch);
        self.x += 1;
        if self.x == self.cols {
            self.newline();
        }
    }

    /// Draws ASCII; a UTF-8 character outside it shows as one '?', other
    /// control bytes as nothing.
    pub fn write_byte(&mut self, b: u8) {
        match b {
            b'\n' => self.newline(),
            b'\r' => self.x = 0,
            0x08 => self.x = self.x.saturating_sub(1),
            b'\t' => loop {
                self.char(b' ');
                if self.x % 8 == 0 {
                    break;
                }
            },
            b' '..=b'~' => self.char(b),
            0xC0.. => self.char(b'?'),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    fn fb(w: u32, h: u32) -> BootFramebuffer {
        BootFramebuffer {
            phys_base: 0,
            size: (w * h * 4) as u64,
            width: w,
            height: h,
            stride_pixels: w,
            pixel_format: BootPixelFormat::Bgrx8888 as u32,
            red_mask: 0,
            green_mask: 0,
            blue_mask: 0,
            reserved_mask: 0,
        }
    }

    #[test]
    fn scrolls() {
        let mut mem = std::vec![0u32; 16 * 32];
        // SAFETY: mem covers the framebuffer's size and outlives s.
        let mut s = unsafe { Screen::new(mem.as_mut_ptr() as usize, &fb(16, 32)) }.unwrap();
        // Two rows of two columns: filling the second row scrolls "AB" up
        // into the first.
        for &b in b"\nAB" {
            s.write_byte(b);
        }
        assert_eq!((s.x, s.y), (0, 1));
        assert_eq!(&s.text[..4], b"AB  ");
        // Row 6 of 'A' is "##...##.": the top-left cell now shows it.
        assert_eq!(mem[6 * 16], 0x00AA_AAAA);
        assert_eq!(mem[6 * 16 + 2], 0);
        s.write_byte(b'C');
        s.write_byte(0x08);
        s.write_byte(0xE2);
        s.write_byte(0x82);
        assert_eq!(&s.text[..4], b"AB? ");
    }

    #[test]
    fn rejects() {
        let mut f = fb(16, 32);
        f.pixel_format = BootPixelFormat::None as u32;
        // SAFETY: never drawn: both are rejected first.
        unsafe {
            assert!(Screen::new(0x1000, &f).is_none());
            f.pixel_format = BootPixelFormat::Rgbx8888 as u32;
            f.size = 16;
            assert!(Screen::new(0x1000, &f).is_none());
        }
    }
}
