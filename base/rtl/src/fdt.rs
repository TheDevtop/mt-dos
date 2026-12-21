// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Flattened device tree scanner. parse validates the whole structure block
//! once; the iterators after it assume that and stop at anything unexpected.

use base_abi::{MTOS_ERR_BAD_FORMAT, MtStatus};

pub const FDT_MAGIC: u32 = 0xd00d_feed;
pub const MAX_DEPTH: usize = 16;

const HDR_LEN: usize = 40;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;

// Defaults when a parent has no #address-cells / #size-cells.
const ADDR_CELLS: u32 = 2;
const SIZE_CELLS: u32 = 1;

#[derive(Debug, Clone, Copy)]
pub struct Fdt<'a> {
    structs: &'a [u8],
    strings: &'a [u8],
}

#[derive(Debug, Clone, Copy)]
pub struct Node<'a> {
    fdt: Fdt<'a>,
    props: usize,
    pub name: &'a str,
    pub depth: usize,
    pub addr_cells: u32,
    pub size_cells: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prop<'a> {
    pub name: &'a str,
    pub value: &'a [u8],
}

fn be32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn align4(n: usize) -> Option<usize> {
    Some(n.checked_add(3)? & !3)
}

// NUL-terminated UTF-8 string at off; returns it and the offset past the NUL.
fn cstr(b: &[u8], off: usize) -> Option<(&str, usize)> {
    let rest = b.get(off..)?;
    let n = rest.iter().position(|&c| c == 0)?;
    let s = core::str::from_utf8(&rest[..n]).ok()?;
    Some((s, off + n + 1))
}

/// A string property value without its terminating NUL.
pub fn str_prop(v: &[u8]) -> Option<&str> {
    let v = v.strip_suffix(&[0]).unwrap_or(v);
    core::str::from_utf8(v).ok()
}

pub fn parse(bytes: &[u8]) -> Result<Fdt<'_>, MtStatus> {
    let bad = MTOS_ERR_BAD_FORMAT;
    let h = |i: usize| be32(bytes, i * 4).ok_or(bad);
    if bytes.len() < HDR_LEN || h(0)? != FDT_MAGIC {
        return Err(bad);
    }
    let total = h(1)? as usize;
    if total < HDR_LEN || total > bytes.len() || h(5)? < 17 || h(6)? > 17 {
        return Err(bad);
    }
    let block = |off: u32, len: u32| {
        let off = off as usize;
        let end = off.checked_add(len as usize)?;
        if end > total {
            return None;
        }
        bytes.get(off..end)
    };
    let structs = block(h(2)?, h(9)?).ok_or(bad)?;
    let strings = block(h(3)?, h(8)?).ok_or(bad)?;
    let fdt = Fdt { structs, strings };
    fdt.check().ok_or(bad)?;
    Ok(fdt)
}

impl<'a> Fdt<'a> {
    fn check(&self) -> Option<()> {
        let b = self.structs;
        let mut off = 0;
        let mut depth = 0;
        let mut seen_root = false;
        loop {
            let tok = be32(b, off)?;
            off += 4;
            match tok {
                BEGIN_NODE => {
                    // One root only.
                    if depth == 0 && seen_root {
                        return None;
                    }
                    seen_root = true;
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return None;
                    }
                    off = align4(cstr(b, off)?.1)?;
                }
                END_NODE => {
                    depth = usize::checked_sub(depth, 1)?;
                }
                PROP => {
                    if depth == 0 {
                        return None;
                    }
                    let len = be32(b, off)? as usize;
                    let nameoff = be32(b, off + 4)? as usize;
                    cstr(self.strings, nameoff)?;
                    let end = off.checked_add(8)?.checked_add(len)?;
                    if end > b.len() {
                        return None;
                    }
                    off = align4(end)?;
                }
                NOP => {}
                END => return (depth == 0 && seen_root).then_some(()),
                _ => return None,
            }
        }
    }

    pub fn nodes(&self) -> Nodes<'a> {
        Nodes { fdt: *self, off: 0, depth: 0, cells: [(ADDR_CELLS, SIZE_CELLS); MAX_DEPTH] }
    }

    pub fn find_compatible(&self, compat: &str) -> Option<Node<'a>> {
        self.nodes().find(|n| n.is_compatible(compat))
    }

    /// Finds a node by absolute path. A component without a unit address
    /// also matches a node that has one.
    pub fn find_path(&self, path: &str) -> Option<Node<'a>> {
        let path = path.strip_prefix('/')?;
        let mut want = [""; MAX_DEPTH];
        let mut k = 0;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            *want.get_mut(k)? = c;
            k += 1;
        }
        let mut matched = 0;
        for n in self.nodes() {
            if n.depth == 0 {
                if k == 0 {
                    return Some(n);
                }
                continue;
            }
            if n.depth <= matched {
                matched = n.depth - 1;
            }
            if n.depth == matched + 1 && name_matches(n.name, want[matched]) {
                matched += 1;
                if matched == k {
                    return Some(n);
                }
            }
        }
        None
    }

    /// The console node named by /chosen stdout-path, through /aliases.
    pub fn stdout(&self) -> Option<Node<'a>> {
        let chosen = self.find_path("/chosen")?;
        let p = str_prop(chosen.prop("stdout-path")?)?;
        let p = p.split(':').next()?;
        if p.starts_with('/') {
            return self.find_path(p);
        }
        let alias = str_prop(self.find_path("/aliases")?.prop(p)?)?;
        self.find_path(alias)
    }

    /// addr, a reg address of node n, as a CPU physical address: mapped
    /// through the ranges of each bus above n. None if a bus has no ranges
    /// (nothing of it is visible above) or none covers addr.
    pub fn translate(&self, n: &Node<'a>, mut addr: u64) -> Option<u64> {
        let mut up = [None; MAX_DEPTH];
        let mut found = false;
        for m in self.nodes() {
            *up.get_mut(m.depth)? = Some(m);
            if m.props == n.props {
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
        for d in (1..n.depth).rev() {
            let bus: Node<'a> = up[d]?;
            let r = bus.windows("ranges")?;
            if r.value.is_empty() {
                continue;
            }
            addr = r.into_iter().find_map(|(c, p, size)| (addr >= c && addr - c < size).then(|| p + (addr - c)))?;
        }
        Some(addr)
    }

    fn prop_at(&self, off: usize) -> Option<(Prop<'a>, usize)> {
        let len = be32(self.structs, off)? as usize;
        let (name, _) = cstr(self.strings, be32(self.structs, off + 4)? as usize)?;
        let end = off.checked_add(8)?.checked_add(len)?;
        let value = self.structs.get(off + 8..end)?;
        Some((Prop { name, value }, align4(end)?))
    }
}

fn name_matches(node: &str, want: &str) -> bool {
    node == want || (!want.contains('@') && node.split('@').next() == Some(want))
}

impl<'a> Node<'a> {
    pub fn props(&self) -> Props<'a> {
        Props { fdt: self.fdt, off: self.props }
    }

    pub fn prop(&self, name: &str) -> Option<&'a [u8]> {
        self.props().find(|p| p.name == name).map(|p| p.value)
    }

    pub fn is_compatible(&self, compat: &str) -> bool {
        let Some(v) = self.prop("compatible") else {
            return false;
        };
        v.split(|&c| c == 0).any(|s| s == compat.as_bytes())
    }

    /// (address, size) pairs from reg, decoded with the parent's cell counts.
    pub fn reg(&self) -> Reg<'a> {
        Reg { value: self.prop("reg").unwrap_or(&[]), addr_cells: self.addr_cells, size_cells: self.size_cells }
    }

    /// (child, parent, size) windows from dma-ranges: how this bus's
    /// devices see their parent's addresses.
    pub fn dma_ranges(&self) -> Ranges<'a> {
        self.windows("dma-ranges").unwrap_or(Ranges { value: &[], child_cells: 0, parent_cells: 0, size_cells: 0 })
    }

    /// (child, parent, size) windows from ranges: where this bus's
    /// addresses show in its parent's.
    pub fn ranges(&self) -> Ranges<'a> {
        self.windows("ranges").unwrap_or(Ranges { value: &[], child_cells: 0, parent_cells: 0, size_cells: 0 })
    }

    fn windows(&self, name: &str) -> Option<Ranges<'a>> {
        let (child_cells, size_cells) = self.cells();
        Some(Ranges { value: self.prop(name)?, child_cells, parent_cells: self.addr_cells, size_cells })
    }

    fn cells(&self) -> (u32, u32) {
        let get = |name, def| self.prop(name).and_then(|v| be32(v, 0)).unwrap_or(def);
        (get("#address-cells", ADDR_CELLS), get("#size-cells", SIZE_CELLS))
    }
}

pub struct Nodes<'a> {
    fdt: Fdt<'a>,
    off: usize,
    depth: usize,
    // cells[i]: what the open node at depth i declares for its children.
    cells: [(u32, u32); MAX_DEPTH],
}

impl<'a> Iterator for Nodes<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        let b = self.fdt.structs;
        loop {
            let tok = be32(b, self.off)?;
            self.off += 4;
            match tok {
                BEGIN_NODE => {
                    let (name, end) = cstr(b, self.off)?;
                    self.off = align4(end)?;
                    let (addr_cells, size_cells) = match self.depth {
                        0 => (ADDR_CELLS, SIZE_CELLS),
                        d => self.cells[d - 1],
                    };
                    let n = Node { fdt: self.fdt, props: self.off, name, depth: self.depth, addr_cells, size_cells };
                    *self.cells.get_mut(self.depth)? = n.cells();
                    self.depth += 1;
                    return Some(n);
                }
                END_NODE => self.depth = self.depth.checked_sub(1)?,
                PROP => self.off = self.fdt.prop_at(self.off)?.1,
                NOP => {}
                _ => return None,
            }
        }
    }
}

pub struct Props<'a> {
    fdt: Fdt<'a>,
    off: usize,
}

impl<'a> Iterator for Props<'a> {
    type Item = Prop<'a>;

    fn next(&mut self) -> Option<Prop<'a>> {
        loop {
            match be32(self.fdt.structs, self.off)? {
                PROP => {
                    let (p, next) = self.fdt.prop_at(self.off + 4)?;
                    self.off = next;
                    return Some(p);
                }
                NOP => self.off += 4,
                _ => return None,
            }
        }
    }
}

pub struct Reg<'a> {
    value: &'a [u8],
    addr_cells: u32,
    size_cells: u32,
}

impl Iterator for Reg<'_> {
    type Item = (u64, u64);

    fn next(&mut self) -> Option<(u64, u64)> {
        if self.addr_cells == 0 || self.addr_cells > 2 || self.size_cells > 2 {
            return None;
        }
        let a = self.addr_cells as usize * 4;
        let n = a + self.size_cells as usize * 4;
        let (e, rest) = self.value.split_at_checked(n)?;
        self.value = rest;
        Some((number(&e[..a]), number(&e[a..])))
    }
}

// A big-endian number of 4-byte cells; with three (a PCI address), the
// flags cell shifts out and the 64-bit address stays.
fn number(b: &[u8]) -> u64 {
    b.chunks_exact(4).fold(0u64, |v, c| v << 32 | be32(c, 0).unwrap_or(0) as u64)
}

/// (child, parent, size) triples of a ranges or dma-ranges property: child
/// addresses in the bus node's own cells, parent ones in its parent's.
pub struct Ranges<'a> {
    value: &'a [u8],
    child_cells: u32,
    parent_cells: u32,
    size_cells: u32,
}

impl Iterator for Ranges<'_> {
    type Item = (u64, u64, u64);

    fn next(&mut self) -> Option<(u64, u64, u64)> {
        if self.child_cells > 3 || self.parent_cells > 3 || self.size_cells > 2 {
            return None;
        }
        let c = self.child_cells as usize * 4;
        let p = c + self.parent_cells as usize * 4;
        let n = p + self.size_cells as usize * 4;
        if n == 0 {
            return None;
        }
        let (e, rest) = self.value.split_at_checked(n)?;
        self.value = rest;
        Some((number(&e[..c]), number(&e[c..p]), number(&e[p..])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[derive(Default)]
    struct Builder {
        st: Vec<u8>,
        strs: Vec<u8>,
    }

    impl Builder {
        fn tok(&mut self, t: u32) -> &mut Self {
            self.st.extend_from_slice(&t.to_be_bytes());
            self
        }
        fn pad(&mut self) {
            while self.st.len() % 4 != 0 {
                self.st.push(0);
            }
        }
        fn begin(&mut self, name: &str) -> &mut Self {
            self.tok(BEGIN_NODE);
            self.st.extend_from_slice(name.as_bytes());
            self.st.push(0);
            self.pad();
            self
        }
        fn end(&mut self) -> &mut Self {
            self.tok(END_NODE)
        }
        fn prop(&mut self, name: &str, v: &[u8]) -> &mut Self {
            let off = self.strs.len() as u32;
            self.strs.extend_from_slice(name.as_bytes());
            self.strs.push(0);
            self.tok(PROP).tok(v.len() as u32).tok(off);
            self.st.extend_from_slice(v);
            self.pad();
            self
        }
        fn cells(&mut self, name: &str, cells: &[u32]) -> &mut Self {
            let v: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
            self.prop(name, &v)
        }
        fn finish(&mut self) -> Vec<u8> {
            self.tok(END);
            let st_off = HDR_LEN + 16;
            let str_off = st_off + self.st.len();
            let total = str_off + self.strs.len();
            let hdr = [
                FDT_MAGIC,
                total as u32,
                st_off as u32,
                str_off as u32,
                HDR_LEN as u32,
                17,
                16,
                0,
                self.strs.len() as u32,
                self.st.len() as u32,
            ];
            let mut b: Vec<u8> = hdr.iter().flat_map(|w| w.to_be_bytes()).collect();
            b.extend_from_slice(&[0; 16]);
            b.extend_from_slice(&self.st);
            b.extend_from_slice(&self.strs);
            b
        }
    }

    fn virt() -> Vec<u8> {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("chosen")
            .prop("stdout-path", b"serial0:115200n8\0")
            .end()
            .begin("aliases")
            .prop("serial0", b"/pl011@9000000\0")
            .end()
            .begin("pl011@9000000")
            .prop("compatible", b"arm,pl011\0arm,primecell\0")
            .cells("reg", &[0, 0x0900_0000, 0, 0x1000])
            .end()
            .begin("soc")
            .tok(NOP)
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("virtio_mmio@a000000")
            .prop("compatible", b"virtio,mmio\0")
            .cells("reg", &[0x0a00_0000, 0x200, 0x0a00_0200, 0x200])
            .end()
            .end()
            .end();
        b.finish()
    }

    #[test]
    fn walk_and_find() {
        let blob = virt();
        let fdt = parse(&blob).unwrap();
        let names: Vec<(&str, usize)> = fdt.nodes().map(|n| (n.name, n.depth)).collect();
        assert_eq!(
            names,
            [("", 0), ("chosen", 1), ("aliases", 1), ("pl011@9000000", 1), ("soc", 1), ("virtio_mmio@a000000", 2)]
        );

        let uart = fdt.find_compatible("arm,primecell").unwrap();
        assert_eq!(uart.name, "pl011@9000000");
        assert_eq!(uart.reg().collect::<Vec<_>>(), [(0x0900_0000, 0x1000)]);

        let v = fdt.find_compatible("virtio,mmio").unwrap();
        assert_eq!(v.reg().collect::<Vec<_>>(), [(0x0a00_0000, 0x200), (0x0a00_0200, 0x200)]);
        assert!(fdt.find_compatible("arm,pl01").is_none());

        assert_eq!(fdt.find_path("/soc/virtio_mmio").unwrap().name, "virtio_mmio@a000000");
        assert_eq!(fdt.find_path("/").unwrap().depth, 0);
        assert!(fdt.find_path("/virtio_mmio").is_none());
        assert!(fdt.find_path("soc").is_none());
        assert_eq!(fdt.stdout().unwrap().name, "pl011@9000000");

        let soc = fdt.find_path("/soc").unwrap();
        let props: Vec<&str> = soc.props().map(|p| p.name).collect();
        assert_eq!(props, ["#address-cells", "#size-cells"]);
    }

    #[test]
    fn stdout_absolute() {
        let mut b = Builder::default();
        b.begin("").begin("chosen").prop("stdout-path", b"/uart@0\0").end();
        b.begin("uart@0").end().end();
        let blob = b.finish();
        assert_eq!(parse(&blob).unwrap().stdout().unwrap().name, "uart@0");
    }

    // The BCM2711's layout: /soc maps its 32-bit bus into the 64-bit root.
    #[test]
    fn translate() {
        let mut b = Builder::default();
        b.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[1])
            .begin("soc")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .cells("ranges", &[0x7e00_0000, 0, 0xfe00_0000, 0x0180_0000, 0x4000_0000, 0, 0xff80_0000, 0x0080_0000])
            .cells("dma-ranges", &[0xc000_0000, 0, 0, 0x4000_0000])
            .begin("mailbox@7e00b880")
            .cells("reg", &[0x7e00_b880, 0x40])
            .end()
            .begin("flat")
            .prop("ranges", b"")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("dev@7e300000")
            .cells("reg", &[0x7e30_0000, 0x100])
            .end()
            .end()
            .end()
            .begin("closed")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .begin("dev@0")
            .cells("reg", &[0, 0x100])
            .end()
            .end()
            .end();
        let blob = b.finish();
        let fdt = parse(&blob).unwrap();
        let at = |path: &str| {
            let n = fdt.find_path(path).unwrap();
            fdt.translate(&n, n.reg().next().unwrap().0)
        };
        assert_eq!(at("/soc/mailbox"), Some(0xfe00_b880));
        assert_eq!(at("/soc/flat/dev"), Some(0xfe30_0000));
        assert_eq!(at("/closed/dev"), None);
        let m = fdt.find_path("/soc/mailbox").unwrap();
        assert_eq!(fdt.translate(&m, 0x4004_1000), Some(0xff84_1000));
        assert_eq!(fdt.translate(&m, 0x8000_0000), None);
        let soc = fdt.find_path("/soc").unwrap();
        assert_eq!(soc.dma_ranges().collect::<Vec<_>>(), [(0xc000_0000, 0, 0x4000_0000)]);
        assert_eq!(m.dma_ranges().count(), 0);
    }

    fn rejects(blob: &[u8]) {
        assert_eq!(parse(blob).err(), Some(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn malformed_header() {
        let blob = virt();
        rejects(&blob[..HDR_LEN - 1]);
        for n in 0..blob.len() {
            rejects(&blob[..n]);
        }
        let mut b = blob.clone();
        b[0] = 0;
        rejects(&b);
        let mut b = blob.clone();
        b[23] = 16; // version
        rejects(&b);
        let mut b = blob.clone();
        b[27] = 18; // last_comp_version
        rejects(&b);
        let mut b = blob.clone();
        b[39] = 0xff; // size_dt_struct past total
        rejects(&b);
    }

    #[test]
    fn malformed_structure() {
        rejects(&Builder::default().begin("").finish());
        rejects(&Builder::default().begin("").end().end().finish());
        rejects(&Builder::default().prop("x", b"").begin("").end().finish());
        rejects(&Builder::default().begin("").end().begin("").end().finish());
        rejects(&Builder::default().begin("").tok(7).end().finish());
        let mut b = Builder::default();
        for _ in 0..=MAX_DEPTH {
            b.begin("n");
        }
        for _ in 0..=MAX_DEPTH {
            b.end();
        }
        rejects(&b.finish());
        // Property name offset outside the strings block.
        let mut b = Builder::default();
        b.begin("").prop("x", b"");
        b.st.truncate(b.st.len() - 4);
        b.tok(1000);
        rejects(&b.end().finish());
        // Property value runs past the structure block.
        let mut b = Builder::default();
        b.begin("").tok(PROP).tok(64).tok(0);
        b.strs.push(0);
        rejects(&b.finish());
    }

    #[test]
    fn corrupt_bytes_never_panic() {
        let blob = virt();
        for i in 0..blob.len() {
            for v in [0x00, 0x01, 0x03, 0x09, 0x7f, 0xff] {
                let mut b = blob.clone();
                b[i] = v;
                if let Ok(fdt) = parse(&b) {
                    for n in fdt.nodes() {
                        n.props().count();
                        n.reg().count();
                        n.dma_ranges().count();
                        fdt.translate(&n, 0);
                    }
                    fdt.stdout();
                    fdt.find_path("/soc/virtio_mmio");
                }
            }
        }
    }
}
