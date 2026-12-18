// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lock-free rings over a shared memory region.
//!
//! Spsc is a byte stream: one producer, one consumer. Mpsc carries
//! fixed-size records: any number of producers, one consumer.
//!
//! The peer may live in another address space and may be hostile. Each side
//! keeps its own index privately and reads the peer's index exactly once per
//! operation, rejecting any snapshot that cannot be valid.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

#[cfg(test)]
extern crate std;

use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

/// Region header: two indices on separate cache lines.
pub const HEADER_LEN: usize = 128;
const HEAD: usize = 0;
const TAIL: usize = 64;
const SEQ_LEN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    /// Region too small, misaligned, or capacity not a power of two.
    BadRegion,
    /// Record length differs from the ring's slot size.
    BadLength,
    /// The peer published an impossible index.
    Corrupt,
}

#[derive(Clone, Copy)]
struct Region {
    base: *mut u8,
    cap: u32,
}

impl Region {
    fn new(base: *mut u8, len: usize, stride: usize) -> Result<Region, RingError> {
        if base.is_null() || !(base as usize).is_multiple_of(64) || len < HEADER_LEN {
            return Err(RingError::BadRegion);
        }
        let n = (len - HEADER_LEN) / stride;
        if n == 0 || !n.is_power_of_two() || n > 1 << 31 || n * stride != len - HEADER_LEN {
            return Err(RingError::BadRegion);
        }
        Ok(Region { base, cap: n as u32 })
    }

    fn index(&self, off: usize) -> &AtomicU32 {
        // SAFETY: Region::new checked base is 64-aligned and len covers the
        // header; the constructor's caller guarantees the memory stays mapped
        // and is only accessed atomically at these offsets.
        unsafe { AtomicU32::from_ptr(self.base.add(off).cast()) }
    }

    // Dereferencing the result is the caller's unsafe step.
    fn data(&self, off: usize) -> *mut u8 {
        self.base.wrapping_add(HEADER_LEN + off)
    }

    fn seq(&self, slot: usize, i: u32) -> &AtomicU32 {
        let off = HEADER_LEN + (i & (self.cap - 1)) as usize * stride(slot);
        // SAFETY: off is a slot start inside the region; slots are 8-aligned
        // since base is 64-aligned and stride a multiple of 8.
        unsafe { AtomicU32::from_ptr(self.base.add(off).cast()) }
    }

    fn rec(&self, slot: usize, i: u32) -> *mut u8 {
        self.data((i & (self.cap - 1)) as usize * stride(slot) + SEQ_LEN)
    }
}

pub const fn spsc_len(cap: usize) -> usize {
    HEADER_LEN + cap
}

pub struct SpscProducer {
    r: Region,
    head: u32,
}

pub struct SpscConsumer {
    r: Region,
    tail: u32,
}

impl SpscProducer {
    /// # Safety
    /// base..base+len must be mapped, readable and writable for the life of
    /// the producer, start zeroed or as left by a previous producer, and be
    /// shared with at most one SpscConsumer. At most one SpscProducer may
    /// exist for a region at any time.
    pub unsafe fn new(base: *mut u8, len: usize) -> Result<SpscProducer, RingError> {
        let r = Region::new(base, len, 1)?;
        let head = r.index(HEAD).load(Ordering::Relaxed);
        Ok(SpscProducer { r, head })
    }

    /// Copies as much of buf as fits; returns the number of bytes written.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize, RingError> {
        let tail = self.r.index(TAIL).load(Ordering::Acquire);
        let used = self.head.wrapping_sub(tail);
        if used > self.r.cap {
            return Err(RingError::Corrupt);
        }
        let n = buf.len().min((self.r.cap - used) as usize);
        let at = (self.head & (self.r.cap - 1)) as usize;
        let first = n.min(self.r.cap as usize - at);
        // SAFETY: [at, at+first) and [0, n-first) are inside the data area and
        // free: the consumer read past them before publishing tail.
        unsafe {
            ptr::copy_nonoverlapping(buf.as_ptr(), self.r.data(at), first);
            ptr::copy_nonoverlapping(buf.as_ptr().add(first), self.r.data(0), n - first);
        }
        self.head = self.head.wrapping_add(n as u32);
        self.r.index(HEAD).store(self.head, Ordering::Release);
        Ok(n)
    }
}

impl SpscConsumer {
    /// # Safety
    /// As SpscProducer::new, with the roles swapped.
    pub unsafe fn new(base: *mut u8, len: usize) -> Result<SpscConsumer, RingError> {
        let r = Region::new(base, len, 1)?;
        let tail = r.index(TAIL).load(Ordering::Relaxed);
        Ok(SpscConsumer { r, tail })
    }

    /// Copies up to out.len() bytes; returns the number read, 0 when empty.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, RingError> {
        let head = self.r.index(HEAD).load(Ordering::Acquire);
        let avail = head.wrapping_sub(self.tail);
        if avail > self.r.cap {
            return Err(RingError::Corrupt);
        }
        let n = out.len().min(avail as usize);
        let at = (self.tail & (self.r.cap - 1)) as usize;
        let first = n.min(self.r.cap as usize - at);
        // SAFETY: [at, at+first) and [0, n-first) are inside the data area and
        // were published by the producer's release store of head.
        unsafe {
            ptr::copy_nonoverlapping(self.r.data(at), out.as_mut_ptr(), first);
            ptr::copy_nonoverlapping(self.r.data(0), out.as_mut_ptr().add(first), n - first);
        }
        self.tail = self.tail.wrapping_add(n as u32);
        self.r.index(TAIL).store(self.tail, Ordering::Release);
        Ok(n)
    }
}

// Each slot is a sequence word followed by the record, padded to 8 bytes.
const fn stride(slot: usize) -> usize {
    (SEQ_LEN + slot).next_multiple_of(8)
}

pub const fn mpsc_len(cap: usize, slot: usize) -> usize {
    HEADER_LEN + cap * stride(slot)
}

pub struct MpscProducer {
    r: Region,
    slot: usize,
}

pub struct MpscConsumer {
    r: Region,
    slot: usize,
    pos: u32,
}

/// Sets up a region for Mpsc use. Done once, by the region's creator, before
/// any producer or consumer attaches.
///
/// # Safety
/// base..base+len must be mapped and writable, and no other code may access
/// it during the call.
pub unsafe fn mpsc_init(base: *mut u8, len: usize, slot: usize) -> Result<(), RingError> {
    let r = Region::new(base, len, stride(slot))?;
    r.index(HEAD).store(0, Ordering::Relaxed);
    r.index(TAIL).store(0, Ordering::Relaxed);
    for i in 0..r.cap {
        r.seq(slot, i).store(i, Ordering::Relaxed);
    }
    Ok(())
}

impl MpscProducer {
    /// # Safety
    /// base..base+len must be mapped, readable and writable for the life of
    /// the producer, set up by mpsc_init with the same slot size, and shared
    /// with at most one MpscConsumer.
    pub unsafe fn new(base: *mut u8, len: usize, slot: usize) -> Result<MpscProducer, RingError> {
        Ok(MpscProducer { r: Region::new(base, len, stride(slot))?, slot })
    }

    /// Appends rec; returns false when the ring is full.
    pub fn push(&self, rec: &[u8]) -> Result<bool, RingError> {
        if rec.len() != self.slot {
            return Err(RingError::BadLength);
        }
        let head = self.r.index(HEAD);
        let mut pos = head.load(Ordering::Relaxed);
        loop {
            let seq = self.r.seq(self.slot, pos).load(Ordering::Acquire);
            match (seq.wrapping_sub(pos) as i32).signum() {
                0 => {
                    if head.compare_exchange_weak(pos, pos.wrapping_add(1), Ordering::Relaxed, Ordering::Relaxed).is_err() {
                        pos = head.load(Ordering::Relaxed);
                        continue;
                    }
                    // SAFETY: winning the CAS on pos gives this producer sole
                    // ownership of the slot until seq is published below.
                    unsafe { ptr::copy_nonoverlapping(rec.as_ptr(), self.r.rec(self.slot, pos), self.slot) };
                    self.r.seq(self.slot, pos).store(pos.wrapping_add(1), Ordering::Release);
                    return Ok(true);
                }
                -1 => return Ok(false),
                // Another producer took pos; head must have moved past it.
                _ => {
                    let p = head.load(Ordering::Relaxed);
                    if p == pos {
                        return Err(RingError::Corrupt);
                    }
                    pos = p;
                }
            }
        }
    }
}

impl MpscConsumer {
    /// # Safety
    /// As MpscProducer::new; at most one MpscConsumer may exist for a region
    /// at any time.
    pub unsafe fn new(base: *mut u8, len: usize, slot: usize) -> Result<MpscConsumer, RingError> {
        let r = Region::new(base, len, stride(slot))?;
        let pos = r.index(TAIL).load(Ordering::Relaxed);
        Ok(MpscConsumer { r, slot, pos })
    }

    /// Takes the next record into out; returns false when the ring is empty.
    pub fn pop(&mut self, out: &mut [u8]) -> Result<bool, RingError> {
        if out.len() != self.slot {
            return Err(RingError::BadLength);
        }
        let seq = self.r.seq(self.slot, self.pos).load(Ordering::Acquire);
        if seq != self.pos.wrapping_add(1) {
            return Ok(false);
        }
        // SAFETY: seq == pos + 1 means a producer finished writing this slot
        // and published it with a release store; no producer reuses it until
        // seq is advanced by cap below.
        unsafe { ptr::copy_nonoverlapping(self.r.rec(self.slot, self.pos), out.as_mut_ptr(), self.slot) };
        self.r.seq(self.slot, self.pos).store(self.pos.wrapping_add(self.r.cap), Ordering::Release);
        self.pos = self.pos.wrapping_add(1);
        self.r.index(TAIL).store(self.pos, Ordering::Relaxed);
        Ok(true)
    }
}

// SAFETY: the handles hold a raw pointer to shared memory whose lifetime the
// constructor's caller guarantees; all cross-thread access goes through
// atomics or slots owned per the protocol above.
unsafe impl Send for SpscProducer {}
// SAFETY: as above.
unsafe impl Send for SpscConsumer {}
// SAFETY: as above.
unsafe impl Send for MpscProducer {}
// SAFETY: push takes &self and claims slots by CAS, so producers may be shared.
unsafe impl Sync for MpscProducer {}
// SAFETY: as above.
unsafe impl Send for MpscConsumer {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use std::vec::Vec;

    #[repr(C, align(64))]
    struct Mem([u8; 4096]);

    fn mem() -> std::boxed::Box<Mem> {
        std::boxed::Box::new(Mem([0; 4096]))
    }

    #[test]
    fn region_checks() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        // SAFETY: m outlives every handle made in this test.
        unsafe {
            assert!(SpscProducer::new(p, spsc_len(16)).is_ok());
            assert_eq!(SpscProducer::new(p, spsc_len(12)).err(), Some(RingError::BadRegion));
            assert_eq!(SpscProducer::new(p, HEADER_LEN).err(), Some(RingError::BadRegion));
            assert_eq!(SpscProducer::new(p.add(8), spsc_len(16)).err(), Some(RingError::BadRegion));
            assert_eq!(SpscProducer::new(ptr::null_mut(), spsc_len(16)).err(), Some(RingError::BadRegion));
            assert_eq!(mpsc_init(p, mpsc_len(8, 12) + 1, 12), Err(RingError::BadRegion));
        }
    }

    #[test]
    fn spsc_wrap() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        // SAFETY: m outlives both handles; one of each.
        let (mut tx, mut rx) = unsafe { (SpscProducer::new(p, spsc_len(8)).unwrap(), SpscConsumer::new(p, spsc_len(8)).unwrap()) };
        let mut out = [0u8; 16];
        assert_eq!(rx.read(&mut out), Ok(0));
        assert_eq!(tx.write(b"abcdef"), Ok(6));
        assert_eq!(rx.read(&mut out[..4]), Ok(4));
        assert_eq!(&out[..4], b"abcd");
        assert_eq!(tx.write(b"0123456789"), Ok(6));
        assert_eq!(tx.write(b"x"), Ok(0));
        assert_eq!(rx.read(&mut out), Ok(8));
        assert_eq!(&out[..8], b"ef012345");
    }

    #[test]
    fn spsc_corrupt_peer() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        // SAFETY: m outlives both handles.
        let (mut tx, mut rx) = unsafe { (SpscProducer::new(p, spsc_len(8)).unwrap(), SpscConsumer::new(p, spsc_len(8)).unwrap()) };
        // A hostile consumer moves tail ahead of head, a hostile producer
        // moves head too far ahead.
        // SAFETY: the header words are always accessed atomically.
        let (head, tail) = unsafe { (AtomicU32::from_ptr(p.add(HEAD).cast()), AtomicU32::from_ptr(p.add(TAIL).cast())) };
        tail.store(5, Ordering::Relaxed);
        assert_eq!(tx.write(b"a"), Err(RingError::Corrupt));
        tail.store(0, Ordering::Relaxed);
        head.store(9, Ordering::Relaxed);
        assert_eq!(rx.read(&mut [0; 4]), Err(RingError::Corrupt));
    }

    #[test]
    fn spsc_threads() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        let len = spsc_len(64);
        // SAFETY: m outlives both threads (joined below).
        let (mut tx, mut rx) = unsafe { (SpscProducer::new(p, len).unwrap(), SpscConsumer::new(p, len).unwrap()) };
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7) as u8).collect();
        let want = data.clone();
        let t = thread::spawn(move || {
            let mut off = 0;
            while off < data.len() {
                off += tx.write(&data[off..(off + 13).min(data.len())]).unwrap();
            }
        });
        let mut got = Vec::new();
        let mut buf = [0u8; 29];
        while got.len() < want.len() {
            let n = rx.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        t.join().unwrap();
        assert_eq!(got, want);
    }

    #[test]
    fn mpsc_basic() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        let len = mpsc_len(4, 3);
        // SAFETY: m outlives both handles.
        let (tx, mut rx) = unsafe {
            mpsc_init(p, len, 3).unwrap();
            (MpscProducer::new(p, len, 3).unwrap(), MpscConsumer::new(p, len, 3).unwrap())
        };
        let mut out = [0u8; 3];
        assert_eq!(rx.pop(&mut out), Ok(false));
        assert_eq!(tx.push(b"ab"), Err(RingError::BadLength));
        for i in 0..4u8 {
            assert_eq!(tx.push(&[i; 3]), Ok(true));
        }
        assert_eq!(tx.push(b"zzz"), Ok(false));
        for round in 0..3u8 {
            assert_eq!(rx.pop(&mut out), Ok(true));
            assert_eq!(tx.push(&[10 + round; 3]), Ok(true));
        }
        let mut seen = Vec::new();
        while rx.pop(&mut out).unwrap() {
            seen.push(out[0]);
        }
        assert_eq!(seen, [3, 10, 11, 12]);
    }

    #[test]
    fn mpsc_corrupt_peer() {
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        let len = mpsc_len(4, 8);
        // SAFETY: m outlives the handle; slot 0's sequence word is atomic.
        let (tx, seq) = unsafe {
            mpsc_init(p, len, 8).unwrap();
            (MpscProducer::new(p, len, 8).unwrap(), AtomicU32::from_ptr(p.add(HEADER_LEN).cast()))
        };
        seq.store(7, Ordering::Relaxed);
        assert_eq!(tx.push(&[0; 8]), Err(RingError::Corrupt));
    }

    #[test]
    fn mpsc_threads() {
        const N: u32 = 20_000;
        let mut m = mem();
        let p = m.0.as_mut_ptr();
        let len = mpsc_len(64, 8);
        // SAFETY: m outlives all threads (joined below).
        let (tx, mut rx) = unsafe {
            mpsc_init(p, len, 8).unwrap();
            (Arc::new(MpscProducer::new(p, len, 8).unwrap()), MpscConsumer::new(p, len, 8).unwrap())
        };
        let ts: Vec<_> = (0..4u32)
            .map(|t| {
                let tx = tx.clone();
                thread::spawn(move || {
                    for i in 0..N {
                        let rec = ((t as u64) << 32 | i as u64).to_le_bytes();
                        while !tx.push(&rec).unwrap() {
                            thread::yield_now();
                        }
                    }
                })
            })
            .collect();
        let mut next = [0u32; 4];
        let mut out = [0u8; 8];
        let mut n = 0;
        while n < 4 * N {
            if !rx.pop(&mut out).unwrap() {
                thread::yield_now();
                continue;
            }
            let v = u64::from_le_bytes(out);
            let (t, i) = ((v >> 32) as usize, v as u32);
            assert_eq!(i, next[t], "producer {t} out of order");
            next[t] += 1;
            n += 1;
        }
        for t in ts {
            t.join().unwrap();
        }
    }
}
