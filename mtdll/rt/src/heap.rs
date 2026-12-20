// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The MtHeap* allocator (29A). Requests up to 32 KiB, aligned at most
//! to a page, come from power-of-two size classes, each a freelist plus a
//! bump region carved out of 64 KiB anonymous sections. Larger ones get
//! a section of their own, unmapped again by free. Callers give free the
//! size and align they allocated with, so blocks carry no header.

use base_abi::{MTOS_INVALID_FID, MTOS_PROT_READ, MTOS_PROT_WRITE};
use mtdll_sys as sys;

use crate::{Mutex, PAGE};

const MIN_SHIFT: u32 = 4;
const MAX_SHIFT: u32 = 15;
const CLASSES: usize = (MAX_SHIFT - MIN_SHIFT + 1) as usize;
const CHUNK: usize = 64 * 1024;

struct Heap {
    // Head of each class's freelist; a free block holds the next one.
    free: [usize; CLASSES],
    // Each class's bump region: next..end is unused.
    next: [usize; CLASSES],
    end: [usize; CLASSES],
}

static HEAP: Mutex<Heap> = Mutex::new(Heap { free: [0; CLASSES], next: [0; CLASSES], end: [0; CLASSES] });

/// The size class for (size, align), or None for a large block.
fn class(size: usize, align: usize) -> Option<usize> {
    if align > PAGE {
        return None;
    }
    let n = size.max(align).max(1 << MIN_SHIFT).checked_next_power_of_two()?;
    if n > 1 << MAX_SHIFT {
        return None;
    }
    Some((n.trailing_zeros() - MIN_SHIFT) as usize)
}

/// A fresh read-write anonymous mapping of len bytes aligned to align.
fn map_anon(len: usize, align: usize) -> Option<usize> {
    let sec = sys::create_section(len as u64, MTOS_PROT_READ | MTOS_PROT_WRITE, MTOS_INVALID_FID).ok()?;
    let r = if align <= PAGE {
        sys::map_view(sec, 0, len, MTOS_PROT_READ | MTOS_PROT_WRITE, 0).ok()
    } else {
        sys::reserve_range(len, align).ok().and_then(|base| {
            let r = sys::map_view(sec, 0, len, MTOS_PROT_READ | MTOS_PROT_WRITE, base);
            if r.is_err() {
                // SAFETY: base..base+len is the reservation made above.
                let _ = unsafe { sys::unmap_view(base, len) };
            }
            r.ok()
        })
    };
    // The view keeps the section.
    let _ = sys::close_handle(sec);
    r
}

/// MtHeapAlloc: null for a bad align or no memory; size 0 gets align
/// itself, a dangling pointer that free ignores.
pub fn alloc(size: usize, align: usize) -> *mut u8 {
    if !align.is_power_of_two() {
        return core::ptr::null_mut();
    }
    if size == 0 {
        return align as *mut u8;
    }
    let Some(c) = class(size, align) else {
        let Some(len) = size.checked_next_multiple_of(PAGE) else {
            return core::ptr::null_mut();
        };
        return map_anon(len, align).unwrap_or(0) as *mut u8;
    };
    let mut h = HEAP.lock();
    let p = h.free[c];
    if p != 0 {
        // SAFETY: a free block of this class holds the next one's address.
        h.free[c] = unsafe { (p as *const usize).read() };
        return p as *mut u8;
    }
    if h.next[c] == h.end[c] {
        let Some(chunk) = map_anon(CHUNK, PAGE) else {
            return core::ptr::null_mut();
        };
        h.next[c] = chunk;
        h.end[c] = chunk + CHUNK;
    }
    let p = h.next[c];
    h.next[c] += 1 << (c as u32 + MIN_SHIFT);
    p as *mut u8
}

/// MtHeapFree.
///
/// # Safety
///
/// ptr must come from alloc or realloc with this size and align, and
/// not be used after.
pub unsafe fn free(ptr: *mut u8, size: usize, align: usize) {
    if ptr.is_null() || size == 0 || !align.is_power_of_two() {
        return;
    }
    let Some(c) = class(size, align) else {
        let len = size.next_multiple_of(PAGE);
        // SAFETY: a large block is a view of its own, given up by the caller.
        let _ = unsafe { sys::unmap_view(ptr as usize, len) };
        return;
    };
    let mut h = HEAP.lock();
    // SAFETY: the block is at least 16 bytes and the caller's no more.
    unsafe { (ptr as *mut usize).write(h.free[c]) };
    h.free[c] = ptr as usize;
}

/// MtHeapRealloc: on failure null, with ptr left as it was.
///
/// # Safety
///
/// As for free, with old as ptr's size.
pub unsafe fn realloc(ptr: *mut u8, old: usize, new: usize, align: usize) -> *mut u8 {
    if ptr.is_null() || old == 0 {
        return alloc(new, align);
    }
    if new == 0 {
        // SAFETY: passed on from the caller.
        unsafe { free(ptr, old, align) };
        return alloc(0, align);
    }
    let q = alloc(new, align);
    if q.is_null() {
        return q;
    }
    // SAFETY: both blocks hold at least min(old, new) bytes and are
    // distinct allocations.
    unsafe { core::ptr::copy_nonoverlapping(ptr, q, old.min(new)) };
    // SAFETY: passed on from the caller.
    unsafe { free(ptr, old, align) };
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(class(1, 1), Some(0));
        assert_eq!(class(16, 8), Some(0));
        assert_eq!(class(17, 8), Some(1));
        assert_eq!(class(8, 64), Some(2));
        assert_eq!(class(32 * 1024, 16), Some(CLASSES - 1));
        assert_eq!(class(32 * 1024 + 1, 16), None);
        assert_eq!(class(16, 2 * PAGE), None);
        assert_eq!(class(usize::MAX, 16), None);
    }
}
