// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use alloc::format;
use alloc::string::ToString;
use alloc::vec;

use base_abi::{MTOS_ERR_BUSY, MTOS_ERR_UNSUPPORTED};
use base_proto::{QID_FILE, ReqCtx, Server, WalkResult};
use mtoskrnl_msg::Served;

use super::*;

struct Node {
    name: String,
    dir: bool,
    parent: usize,
    data: Vec<u8>,
}

// A case-sensitive in-memory tree; node 0 is the root, qid.path the index.
struct Ram {
    nodes: Vec<Option<Node>>,
    fids: BTreeMap<u32, usize>,
}

impl Ram {
    fn new() -> Ram {
        let root = Node { name: String::new(), dir: true, parent: 0, data: Vec::new() };
        Ram { nodes: vec![Some(root)], fids: BTreeMap::new() }
    }

    fn add(&mut self, parent: usize, name: &str, dir: bool, data: &[u8]) -> usize {
        self.nodes.push(Some(Node { name: name.to_string(), dir, parent, data: data.to_vec() }));
        self.nodes.len() - 1
    }

    fn node(&self, i: usize) -> &Node {
        self.nodes[i].as_ref().unwrap()
    }

    fn qid(&self, i: usize) -> Qid {
        Qid { kind: if self.node(i).dir { QID_DIR } else { QID_FILE }, version: 0, path: i as u64 }
    }

    fn child(&self, dir: usize, name: &str) -> Option<usize> {
        (1..self.nodes.len()).find(|&i| matches!(&self.nodes[i], Some(n) if n.parent == dir && n.name == name))
    }

    fn fid(&self, fid: u32) -> Result<usize, MtStatus> {
        self.fids.get(&fid).copied().ok_or(MTOS_ERR_NOT_FOUND)
    }
}

impl Server for Ram {
    fn version(&mut self, _: ReqCtx, msize: u32, v: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, if v == base_proto::PROTO_VERSION { base_proto::PROTO_VERSION } else { "unknown" }))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, 0);
        Ok(self.qid(0))
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut cur = self.fid(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            let Some(c) = self.child(cur, n) else {
                break;
            };
            cur = c;
            w.wqid[w.nwqid as usize] = self.qid(c);
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, cur);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        Ok((self.qid(self.fid(fid)?), 0))
    }
    fn create(&mut self, _: ReqCtx, fid: u32, name: &str, _: u8, kind: u8) -> Result<(Qid, u32), MtStatus> {
        let d = self.fid(fid)?;
        if self.child(d, name).is_some() {
            return Err(base_abi::MTOS_ERR_EXISTS);
        }
        let n = self.add(d, name, kind == QID_DIR, b"");
        self.fids.insert(fid, n);
        Ok((self.qid(n), 0))
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let n = self.node(self.fid(fid)?);
        if n.dir {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let d = &n.data[(offset as usize).min(n.data.len())..];
        let k = d.len().min(out.len());
        out[..k].copy_from_slice(&d[..k]);
        Ok(k)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, offset: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let i = self.fid(fid)?;
        let n = self.nodes[i].as_mut().unwrap();
        let end = offset as usize + data.len();
        if n.data.len() < end {
            n.data.resize(end, 0);
        }
        n.data[offset as usize..end].copy_from_slice(data);
        Ok(data.len())
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        let i = self.fid(fid)?;
        *out = Stat::new(self.qid(i), 0, self.node(i).data.len() as u64, 0);
        out.set_name(&self.node(i).name)
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_UNSUPPORTED)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        let i = self.fids.remove(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        if self.node(i).dir && (1..self.nodes.len()).any(|c| matches!(&self.nodes[c], Some(n) if n.parent == i)) {
            return Err(MTOS_ERR_BUSY);
        }
        self.nodes[i] = None;
        Ok(())
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

fn open_ram(r: Ram) -> ChannelId {
    msg::open_channel(Arc::new(Served::new(r))).unwrap()
}

// \Dir\File.txt = "hello", \Dir\Sub\, and a 20-deep chain \d\d\...\deep.
fn sample() -> Ram {
    let mut r = Ram::new();
    let d = r.add(0, "Dir", true, b"");
    r.add(d, "File.txt", false, b"hello");
    r.add(d, "Sub", true, b"");
    let mut p = r.add(0, "d", true, b"");
    for _ in 0..19 {
        p = r.add(p, "d", true, b"");
    }
    r.add(p, "deep", false, b"bottom");
    r
}

fn ns() -> Namespace {
    Namespace::new(ClientId(42))
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parse_rules() {
    let mut io = ProcessIoState::new();
    let p = parse("C:\\Foo\\.\\bar\\..\\Baz\\", &io).unwrap();
    assert_eq!((p.root, p.segments, p.expect_dir), (RootPrefix::Drive(b'C'), strs(&["Foo", "Baz"]), true));
    assert_eq!(parse("\\\\a\\\\b", &io).unwrap().segments, strs(&["a", "b"]));
    io.drive_cwds[2] = Some(strs(&["Dir"]));
    assert_eq!(parse("c:x", &io).unwrap().segments, strs(&["Dir", "x"]));
    io.cwd = CwdPath { root: RootPrefix::Drive(b'D'), segments: strs(&["W"]) };
    let p = parse("rel", &io).unwrap();
    assert_eq!((p.root, p.segments), (RootPrefix::Drive(b'D'), strs(&["W", "rel"])));
    assert!(parse("..\\..\\..", &io).unwrap().segments.is_empty());
    for bad in ["", "a/b", "a\0b"] {
        assert_eq!(parse(bad, &io), Err(MTOS_ERR_INVALID_ARG));
    }
    assert_eq!(fold(&strs(&["MiXed"])), strs(&["mixed"]));
}

#[test]
fn walk_case_and_read() {
    let mut n = ns();
    n.mount(open_ram(sample()), "\\Test", MTOS_BIND_REPLACE, b"").unwrap();
    // The prefix folds case; names below it go to the server as written.
    let (f, q) = n.walk("\\TEST\\Dir\\File.txt").unwrap();
    assert_eq!(q.kind, base_proto::QID_FILE);
    assert_eq!(n.walk("\\test\\dir\\file.txt"), Err(MTOS_ERR_NOT_FOUND));
    assert_eq!(n.read(f, 0, 10), Err(MTOS_ERR_INVALID_ARG));
    assert!(n.open(f, 0).unwrap() > 0);
    assert_eq!(n.read(f, 1, 10).unwrap(), b"ello");
    assert_eq!(n.write(f, 5, b"!").unwrap(), 1);
    assert_eq!(n.read(f, 0, 10).unwrap(), b"hello!");
    assert_eq!(n.stat(f).unwrap().name(), "File.txt");
    n.clunk(f).unwrap();
    assert_eq!(n.clunk(f), Err(MTOS_ERR_INVALID_ARG));

    let (f, _) = n.walk("\\test\\Dir\\File.txt\\").unwrap();
    assert_eq!(n.open(f, 0), Err(MTOS_ERR_NOT_DIR));
    let deep = format!("\\test{}\\deep", "\\d".repeat(20));
    let (f, _) = n.walk(&deep).unwrap();
    n.open(f, 0).unwrap();
    assert_eq!(n.read(f, 0, 10).unwrap(), b"bottom");
}

#[test]
fn longest_prefix() {
    let mut n = ns();
    let mut a = Ram::new();
    a.add(0, "x", false, b"a");
    let b = sample();
    n.mount(open_ram(a), "\\a", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(open_ram(b), "\\a\\b", MTOS_BIND_REPLACE, b"").unwrap();
    assert!(n.walk("\\a\\x").is_ok());
    assert!(n.walk("\\A\\B\\Dir").is_ok());
    assert_eq!(n.walk("\\a\\b\\x"), Err(MTOS_ERR_NOT_FOUND));
    assert_eq!(n.walk("\\nothing"), Err(MTOS_ERR_NOT_FOUND));
}

#[test]
fn union_and_mcreate() {
    let mut n = ns();
    let mut one = Ram::new();
    one.add(0, "one", false, b"1");
    let mut two = Ram::new();
    two.add(0, "two", false, b"2");
    let c2 = open_ram(two);
    n.mount(open_ram(one), "\\u", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(c2, "\\u", MTOS_BIND_AFTER, b"").unwrap();
    assert!(n.walk("\\u\\one").is_ok() && n.walk("\\u\\two").is_ok());
    let (u, _) = n.walk("\\u").unwrap();
    assert_eq!(n.create(u, "new", 0, base_proto::QID_FILE), Err(MTOS_ERR_ACCESS));

    n.mount(c2, "\\u", MTOS_BIND_AFTER | MTOS_BIND_CREATE, b"").unwrap();
    let (u, _) = n.walk("\\u").unwrap();
    let (f, _, _) = n.create(u, "new", 1, base_proto::QID_FILE).unwrap();
    assert_eq!(n.io.fids.get(f).unwrap().chan, c2);
    // The directory fid survives the create (19A).
    n.create(u, "newer", 1, base_proto::QID_FILE).unwrap();
    assert_eq!(n.create(u, "a\\b", 1, base_proto::QID_FILE), Err(MTOS_ERR_INVALID_ARG));
}

#[test]
fn remove_always_clunks() {
    let mut n = ns();
    n.mount(open_ram(sample()), "\\t", MTOS_BIND_REPLACE, b"").unwrap();
    let (d, _) = n.walk("\\t\\Dir").unwrap();
    let before = n.io.fids.len();
    assert_eq!(n.remove(d), Err(MTOS_ERR_BUSY));
    assert_eq!(n.io.fids.len(), before - 1);
    assert_eq!(n.io.fids.get(d).err(), Some(MTOS_ERR_INVALID_ARG));
}

#[test]
fn cwd_and_bind() {
    let mut n = ns();
    n.mount(open_ram(sample()), "C:\\", MTOS_BIND_REPLACE, b"").unwrap();
    assert_eq!(n.cwd(), "\\");
    n.set_cwd("c:\\Dir").unwrap();
    assert_eq!(n.cwd(), "C:\\Dir");
    assert!(n.walk("File.txt").is_ok());
    n.set_cwd("Sub").unwrap();
    assert_eq!(n.cwd(), "C:\\Dir\\Sub");
    n.set_cwd("\\").unwrap_err();
    assert_eq!(n.set_cwd("C:\\Dir\\File.txt"), Err(MTOS_ERR_NOT_DIR));
    assert_eq!(n.cwd(), "C:\\Dir\\Sub");
    assert!(n.walk("C:..\\File.txt").is_ok());

    n.bind("C:\\Dir", "\\Lib", MTOS_BIND_REPLACE).unwrap();
    assert!(n.walk("\\lib\\File.txt").is_ok());
    assert_eq!(n.bind("C:\\Dir", "\\lib", 3), Err(MTOS_ERR_INVALID_ARG));
}

#[test]
fn child_namespaces() {
    let mut n = ns();
    n.mount(open_ram(sample()), "\\t", MTOS_BIND_REPLACE, b"").unwrap();
    let root = |x: &Namespace| x.mounts.lock().mounts.values().next().unwrap()[0].root_fid;

    let share = n.child(ClientId(43), MTOS_NS_SHARE).unwrap();
    assert!(Arc::ptr_eq(&share.mounts, &n.mounts));
    let mut copy = n.child(ClientId(44), MTOS_NS_COPY).unwrap();
    assert!(!Arc::ptr_eq(&copy.mounts, &n.mounts));
    assert_ne!(root(&copy), root(&n));
    assert!(copy.walk("\\t\\Dir").is_ok());
    let mut clean = n.child(ClientId(45), MTOS_NS_CLEAN).unwrap();
    assert_eq!(clean.walk("\\t\\Dir"), Err(MTOS_ERR_NOT_FOUND));
    assert_eq!(n.child(ClientId(46), 7).err(), Some(MTOS_ERR_INVALID_ARG));
}

#[test]
fn adopt_and_close() {
    let mut n = ns();
    n.mount(open_ram(sample()), "\\t", MTOS_BIND_REPLACE, b"").unwrap();
    let (f, _) = n.walk("\\t\\Dir\\File.txt").unwrap();
    n.open(f, 0).unwrap();
    let mut c = n.child(ClientId(50), MTOS_NS_SHARE).unwrap();
    let g = c.adopt(&n, f).unwrap();
    let (a, b) = (n.io.fids.get(f).unwrap(), c.io.fids.get(g).unwrap());
    assert!(b.open && b.mode == a.mode && b.sfid != a.sfid);
    assert_eq!(c.read(g, 0, 5).unwrap(), b"hello");
    // A shared table keeps its mounts while another namespace uses it.
    c.close();
    assert!(c.io.fids.is_empty());
    assert!(n.walk("\\t\\Dir").is_ok());
    let m = Arc::downgrade(&n.mounts);
    n.close();
    assert!(m.upgrade().is_none());
    assert_eq!(n.walk("\\t\\Dir"), Err(MTOS_ERR_NOT_FOUND));
}

#[test]
fn drives_and_insert() {
    let mut n = Namespace::new(ClientId(60));
    let c = open_ram(sample());
    n.mount(c, "D:\\", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(c, "c:\\x", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(c, "\\sys", MTOS_BIND_REPLACE, b"").unwrap();
    assert_eq!(drives(ClientId(60)), b"CD");
    assert!(drives(ClientId(61)).is_empty());

    let (f, _) = n.walk("D:\\Dir\\File.txt").unwrap();
    let sfid = n.io.fids.get(f).unwrap().sfid;
    let (g, _) = msg::walk(c, ClientId(60), sfid, &[]).unwrap();
    let (qid, _) = msg::open(c, ClientId(60), g.unwrap(), 0).unwrap();
    let h = n.insert(c, g.unwrap(), qid, 0, 0).unwrap();
    assert_eq!(n.read(h, 0, 10).unwrap(), b"hello");
    n.close();
    assert!(drives(ClientId(60)).is_empty());
}
