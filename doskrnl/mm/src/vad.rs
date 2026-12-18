// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Virtual address descriptors: a sorted, non-overlapping interval map of
//! page-aligned ranges.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::section::{PAGE, Section};

#[derive(Clone)]
pub enum Kind {
    /// Address space held for later DosMapView at a fixed address.
    Reserved,
    /// Pages [page, page + len / PAGE) of section.
    View { section: Arc<Section>, page: usize, prot: u32 },
}

#[derive(Clone)]
pub struct Vad {
    pub len: usize,
    pub kind: Kind,
}

impl Vad {
    /// The part of a VAD at start covering [a, b).
    fn slice(&self, start: usize, a: usize, b: usize) -> Vad {
        let kind = match &self.kind {
            Kind::Reserved => Kind::Reserved,
            Kind::View { section, page, prot } => Kind::View { section: section.clone(), page: page + (a - start) / PAGE, prot: *prot },
        };
        Vad { len: b - a, kind }
    }
}

pub struct Vads {
    map: BTreeMap<usize, Vad>,
}

impl Vads {
    pub const fn new() -> Vads {
        Vads { map: BTreeMap::new() }
    }

    pub fn insert(&mut self, start: usize, v: Vad) {
        self.map.insert(start, v);
    }

    /// VADs overlapping [a, b), in address order.
    pub fn overlapping(&self, a: usize, b: usize) -> Vec<(usize, Vad)> {
        let first = self.map.range(..a).next_back().filter(|(s, v)| *s + v.len > a).map(|(s, _)| *s).unwrap_or(a);
        self.map.range(first..b).map(|(s, v)| (*s, v.clone())).collect()
    }

    pub fn at(&self, va: usize) -> Option<(usize, &Vad)> {
        self.map.range(..=va).next_back().filter(|(s, v)| va < *s + v.len).map(|(s, v)| (*s, v))
    }

    pub fn is_free(&self, a: usize, b: usize) -> bool {
        self.overlapping(a, b).is_empty()
    }

    /// (bytes taken by VADs, bytes of them that are views).
    pub fn usage(&self) -> (usize, usize) {
        self.map.values().fold((0, 0), |(all, views), v| match v.kind {
            Kind::Reserved => (all + v.len, views),
            Kind::View { .. } => (all + v.len, views + v.len),
        })
    }

    pub fn within_reserved(&self, a: usize, b: usize) -> bool {
        matches!(self.at(a), Some((s, v)) if matches!(v.kind, Kind::Reserved) && b <= s + v.len)
    }

    /// Removes [a, b) from every VAD, keeping the parts outside, and
    /// returns the parts removed.
    pub fn carve(&mut self, a: usize, b: usize) -> Vec<(usize, Vad)> {
        let mut gone = Vec::new();
        for (s, v) in self.overlapping(a, b) {
            self.map.remove(&s);
            let e = s + v.len;
            if s < a {
                self.map.insert(s, v.slice(s, s, a));
            }
            if e > b {
                self.map.insert(b, v.slice(s, b, e));
            }
            let (x, y) = (s.max(a), e.min(b));
            gone.push((x, v.slice(s, x, y)));
        }
        gone
    }

    /// The lowest address >= lo, aligned to align, with len free bytes
    /// below hi.
    pub fn find_gap(&self, len: usize, align: usize, lo: usize, hi: usize) -> Option<usize> {
        let mut cand = lo.checked_next_multiple_of(align)?;
        for (s, v) in self.map.range(..hi) {
            if cand.checked_add(len)? <= *s {
                break;
            }
            cand = cand.max(s + v.len).checked_next_multiple_of(align)?;
        }
        (cand.checked_add(len)? <= hi).then_some(cand)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(len: usize) -> Vad {
        Vad { len, kind: Kind::Reserved }
    }

    fn spans(v: &Vads) -> Vec<(usize, usize)> {
        v.map.iter().map(|(s, v)| (*s, v.len)).collect()
    }

    #[test]
    fn gaps() {
        let mut v = Vads::new();
        assert_eq!(v.find_gap(0x2000, 0x1000, 0x1_0000, 0x10_0000), Some(0x1_0000));
        v.insert(0x1_0000, r(0x2000));
        v.insert(0x1_3000, r(0x1000));
        assert_eq!(v.find_gap(0x1000, 0x1000, 0x1_0000, 0x10_0000), Some(0x1_2000));
        assert_eq!(v.find_gap(0x2000, 0x1000, 0x1_0000, 0x10_0000), Some(0x1_4000));
        assert_eq!(v.find_gap(0x1000, 0x1_0000, 0x1_0000, 0x10_0000), Some(0x2_0000));
        assert_eq!(v.find_gap(0x10_0000, 0x1000, 0x1_0000, 0x10_0000), None);
    }

    #[test]
    fn carve_splits() {
        let mut v = Vads::new();
        v.insert(0x1_0000, r(0x4000));
        v.insert(0x1_4000, r(0x2000));
        assert!(v.within_reserved(0x1_1000, 0x1_3000));
        assert!(!v.within_reserved(0x1_3000, 0x1_5000));
        let gone = v.carve(0x1_1000, 0x1_5000);
        assert_eq!(gone.iter().map(|(s, v)| (*s, v.len)).collect::<Vec<_>>(), [(0x1_1000, 0x3000), (0x1_4000, 0x1000)]);
        assert_eq!(spans(&v), [(0x1_0000, 0x1000), (0x1_5000, 0x1000)]);
        assert!(v.is_free(0x1_1000, 0x1_5000));
        assert!(!v.is_free(0x1_0000, 0x1_2000));
        assert_eq!(v.at(0x1_5fff).map(|(s, _)| s), Some(0x1_5000));
        assert!(v.at(0x1_6000).is_none());
    }
}
