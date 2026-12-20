// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Small-object pool: power-of-two size classes, each a free list of blocks
//! carved from whole pages. A block of size s is s-aligned because pages
//! are page-aligned.

const PAGE: usize = 4096;
const MIN: usize = 16;
pub const MAX: usize = 2048;
const NCLASS: usize = (MAX / MIN).trailing_zeros() as usize + 1;

/// The class serving size bytes at align, or None if it needs whole pages.
pub fn class(size: usize, align: usize) -> Option<usize> {
    let s = size.max(align).max(MIN).checked_next_power_of_two()?;
    (s <= MAX).then(|| (s / MIN).trailing_zeros() as usize)
}

pub struct Pool {
    free: [usize; NCLASS],
}

impl Pool {
    pub const fn new() -> Pool {
        Pool { free: [0; NCLASS] }
    }

    /// # Safety
    /// page must return unused, writable, page-aligned pages that stay
    /// valid for as long as the pool hands out their blocks.
    pub unsafe fn alloc(&mut self, c: usize, page: &mut dyn FnMut() -> Option<usize>) -> Option<usize> {
        if self.free[c] == 0 {
            let p = page()?;
            for off in (0..PAGE).step_by(MIN << c).rev() {
                // SAFETY: p..p+PAGE is a fresh writable page (caller).
                unsafe { self.free(c, p + off) };
            }
        }
        let b = self.free[c];
        // SAFETY: b heads class c's free list, so its first word holds the next link.
        self.free[c] = unsafe { (b as *const usize).read() };
        Some(b)
    }

    /// # Safety
    /// b must be a class-c block from this pool that nothing uses any more.
    pub unsafe fn free(&mut self, c: usize, b: usize) {
        // SAFETY: b is an unused block of at least MIN bytes (caller).
        unsafe { (b as *mut usize).write(self.free[c]) };
        self.free[c] = b;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::alloc::{Layout, alloc};
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn classes() {
        assert_eq!(class(0, 1), Some(0));
        assert_eq!(class(16, 8), Some(0));
        assert_eq!(class(17, 8), Some(1));
        assert_eq!(class(8, 64), Some(2));
        assert_eq!(class(2048, 1), Some(NCLASS - 1));
        assert_eq!(class(2049, 1), None);
        assert_eq!(class(8, 4096), None);
    }

    #[test]
    fn carve_and_reuse() {
        let mut pages = 0;
        let mut page = || {
            pages += 1;
            // SAFETY: a valid non-zero-sized layout; leaked on purpose.
            Some(unsafe { alloc(Layout::from_size_align(PAGE, PAGE).unwrap()) } as usize)
        };
        let mut p = Pool::new();
        let c = class(1000, 8).unwrap();
        let mut seen = BTreeSet::new();
        for _ in 0..5 {
            // SAFETY: page hands out leaked, page-aligned host pages.
            let b = unsafe { p.alloc(c, &mut page) }.unwrap();
            assert_eq!(b % 1024, 0);
            assert!(seen.insert(b));
        }
        let b = *seen.first().unwrap();
        // SAFETY: b came from this pool and is unused.
        unsafe { p.free(c, b) };
        // SAFETY: as above.
        assert_eq!(unsafe { p.alloc(c, &mut page) }, Some(b));
        drop(page);
        assert_eq!(pages, 2);
    }
}
