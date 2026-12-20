// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-thread completion ring (6A / 17A). A slot is reserved when a
//! request is submitted, so completing never fails or allocates.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_WOULD_BLOCK, MTOS_NO_TAG, MtCompletion, MtStatus};

pub const RING_SLOTS: usize = 64;

pub struct Ring {
    done: VecDeque<MtCompletion>,
    inflight: Vec<u16>,
    next: u16,
}

impl Ring {
    pub const fn new() -> Ring {
        Ring { done: VecDeque::new(), inflight: Vec::new(), next: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.done.is_empty()
    }

    /// Reserves a slot for one request and returns its tag, skipping tags
    /// still in flight.
    pub fn reserve(&mut self) -> Result<u16, MtStatus> {
        let used = self.done.len() + self.inflight.len();
        if used >= RING_SLOTS {
            return Err(MTOS_ERR_WOULD_BLOCK);
        }
        if self.done.try_reserve(self.inflight.len() + 1).is_err() || self.inflight.try_reserve(1).is_err() {
            return Err(MTOS_ERR_NO_MEM);
        }
        loop {
            let t = self.next;
            self.next = self.next.wrapping_add(1);
            if t != MTOS_NO_TAG && !self.inflight.contains(&t) {
                self.inflight.push(t);
                return Ok(t);
            }
        }
    }

    pub fn complete(&mut self, c: MtCompletion) -> Result<(), MtStatus> {
        let i = self.inflight.iter().position(|&t| t == c.tag).ok_or(MTOS_ERR_NOT_FOUND)?;
        self.inflight.swap_remove(i);
        self.done.push_back(c);
        Ok(())
    }

    pub fn cancel(&mut self, tag: u16) {
        self.inflight.retain(|&t| t != tag);
    }

    pub fn drain(&mut self, out: &mut [MtCompletion]) -> usize {
        let n = out.len().min(self.done.len());
        for (o, c) in out.iter_mut().zip(self.done.drain(..n)) {
            *o = c;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(tag: u16) -> MtCompletion {
        MtCompletion { tag, op: 0, flags: 0, status: 0, user_data: tag as u64, bytes: 0, reserved: 0 }
    }

    #[test]
    fn reserve_complete_drain() {
        let mut r = Ring::new();
        let tags: Vec<u16> = (0..RING_SLOTS).map(|_| r.reserve().unwrap()).collect();
        assert_eq!(r.reserve(), Err(MTOS_ERR_WOULD_BLOCK));
        assert_eq!(r.complete(done(999)), Err(MTOS_ERR_NOT_FOUND));
        r.complete(done(tags[3])).unwrap();
        r.complete(done(tags[1])).unwrap();
        // Completed but undrained entries still hold their slots.
        assert_eq!(r.reserve(), Err(MTOS_ERR_WOULD_BLOCK));
        let mut out = [done(0); 1];
        assert_eq!(r.drain(&mut out), 1);
        assert_eq!(out[0].tag, tags[3]);
        assert_eq!(r.reserve(), Ok(RING_SLOTS as u16));
    }

    #[test]
    fn tags_skip_inflight_and_no_tag() {
        let mut r = Ring::new();
        r.next = MTOS_NO_TAG - 1;
        let a = r.reserve().unwrap();
        assert_eq!(a, MTOS_NO_TAG - 1);
        assert_eq!(r.reserve(), Ok(0));
        r.next = a;
        assert_eq!(r.reserve(), Ok(1));
    }
}
