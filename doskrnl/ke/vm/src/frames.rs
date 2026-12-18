// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The PFN database: one reference count per 4 KiB frame of the RAM span.

pub const PAGE: u64 = 4096;

const FREE: u32 = 0;
// Not RAM, or RAM the kernel never gives out (image, firmware, this array).
const RESERVED: u32 = u32::MAX;

pub struct Frames<'a> {
    base: u64,
    refs: &'a mut [u32],
    next: usize,
    nfree: usize,
}

impl<'a> Frames<'a> {
    /// Covers frames [base, base + refs.len()), all reserved.
    pub fn new(base: u64, refs: &'a mut [u32]) -> Frames<'a> {
        refs.fill(RESERVED);
        Frames { base, refs, next: 0, nfree: 0 }
    }

    pub fn nfree(&self) -> usize {
        self.nfree
    }

    fn index(&self, pa: u64) -> Option<usize> {
        let i = (pa / PAGE).checked_sub(self.base)?;
        (i < self.refs.len() as u64).then_some(i as usize)
    }

    /// Releases reserved frames in [pa, pa + n pages) to the free pool,
    /// ignoring any outside the span.
    pub fn release(&mut self, pa: u64, n: u64) {
        for k in 0..n {
            let Some(i) = self.index(pa + k * PAGE) else {
                continue;
            };
            if self.refs[i] == RESERVED {
                self.refs[i] = FREE;
                self.nfree += 1;
            }
        }
    }

    /// Marks free frames in [pa, pa + n pages) reserved.
    pub fn reserve(&mut self, pa: u64, n: u64) {
        for k in 0..n {
            let Some(i) = self.index(pa + k * PAGE) else {
                continue;
            };
            if self.refs[i] == FREE {
                self.refs[i] = RESERVED;
                self.nfree -= 1;
            }
        }
    }

    pub fn alloc(&mut self) -> Option<u64> {
        let n = self.refs.len();
        for k in 0..n {
            let i = (self.next + k) % n;
            if self.refs[i] == FREE {
                self.refs[i] = 1;
                self.nfree -= 1;
                self.next = (i + 1) % n;
                return Some((self.base + i as u64) * PAGE);
            }
        }
        None
    }

    /// n contiguous frames, the first aligned to align frames, all below
    /// max_phys.
    pub fn alloc_run(&mut self, n: usize, align: usize, max_phys: u64) -> Option<u64> {
        if n == 0 || align == 0 || !align.is_power_of_two() {
            return None;
        }
        let mut i = 0;
        while i + n <= self.refs.len() {
            let pfn = self.base + i as u64;
            if pfn % align as u64 != 0 {
                i += 1;
                continue;
            }
            if (pfn + n as u64) * PAGE > max_phys {
                return None;
            }
            match self.refs[i..i + n].iter().position(|&r| r != FREE) {
                Some(busy) => i += busy + 1,
                None => {
                    self.refs[i..i + n].fill(1);
                    self.nfree -= n;
                    return Some(pfn * PAGE);
                }
            }
        }
        None
    }

    /// Drops a reference; returns true if the frame became free.
    pub fn put(&mut self, pa: u64) -> bool {
        let i = self.index(pa).expect("vm: put of frame outside RAM");
        let r = self.refs[i];
        assert!(r != FREE && r != RESERVED, "vm: bad put of {pa:#x}");
        self.refs[i] = r - 1;
        if r - 1 != FREE {
            return false;
        }
        self.nfree += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::vec;

    use super::*;

    #[test]
    fn alloc_free() {
        let mut refs = vec![0; 16];
        let mut f = Frames::new(0x100, &mut refs);
        assert_eq!(f.alloc(), None);
        f.release(0x100 * PAGE, 4);
        f.release(0x200 * PAGE, 4);
        assert_eq!(f.nfree(), 4);
        let a = f.alloc().unwrap();
        let b = f.alloc().unwrap();
        assert_ne!(a, b);
        assert!(f.put(a));
        assert_eq!(f.nfree(), 3);
        f.reserve(0x100 * PAGE, 16);
        assert_eq!(f.nfree(), 0);
        assert_eq!(f.alloc(), None);
    }

    #[test]
    fn runs() {
        let mut refs = vec![0; 32];
        let mut f = Frames::new(0x101, &mut refs);
        f.release(0x101 * PAGE, 32);
        f.reserve(0x104 * PAGE, 1);
        assert_eq!(f.alloc_run(4, 4, u64::MAX), Some(0x108 * PAGE));
        assert_eq!(f.alloc_run(3, 1, u64::MAX), Some(0x101 * PAGE));
        assert_eq!(f.alloc_run(8, 8, u64::MAX), Some(0x110 * PAGE));
        assert_eq!(f.alloc_run(8, 8, 0x118 * PAGE), None);
        assert_eq!(f.alloc_run(64, 1, u64::MAX), None);
        assert_eq!(f.nfree(), 32 - 1 - 4 - 3 - 8);
    }
}
