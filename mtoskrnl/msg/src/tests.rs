// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use base_abi::{MTOS_ERR_ACCESS, MTOS_ERR_CANCELLED, MTOS_ERR_UNSUPPORTED};
use base_proto::{QID_DIR, QID_FILE, Server};

use super::*;

const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const FILE: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };

// A root directory holding one file, "a", containing "hello".
struct One {
    msize: u32,
    version: &'static str,
    fids: BTreeMap<u32, Qid>,
}

impl One {
    fn new(msize: u32, version: &'static str) -> One {
        One { msize, version, fids: BTreeMap::new() }
    }
}

impl Server for One {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize.min(self.msize), self.version))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, ROOT);
        Ok(ROOT)
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut q = *self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        let mut w = WalkResult::default();
        for n in wnames {
            if q != ROOT || *n != "a" {
                break;
            }
            q = FILE;
            w.wqid[w.nwqid as usize] = q;
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, q);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        Ok((*self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)?, 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        if self.fids.get(&fid) != Some(&FILE) {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let data = &b"hello"[(offset as usize).min(5)..];
        let n = data.len().min(out.len());
        out[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, _: u32, _: u64, _: &[u8]) -> Result<usize, MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        out.qid = *self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid);
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(MTOS_ERR_NOT_FOUND)
    }
}

fn chan(msize: u32) -> ChannelId {
    open_channel(Arc::new(Served::new(One::new(msize, PROTO_VERSION)))).unwrap()
}

#[test]
fn version_negotiation() {
    let c = chan(8192);
    assert_eq!(msize(c), Ok(8192));
    assert!(open_channel(Arc::new(Served::new(One::new(8192, "9P2000")))).is_err());
    assert!(open_channel(Arc::new(Served::new(One::new(64, PROTO_VERSION)))).is_err());
}

#[test]
fn walk_open_read_clunk() {
    let c = chan(DEFAULT_MSIZE);
    let me = ClientId(7);
    let (root, q) = attach(c, KERNEL, b"").unwrap();
    assert_eq!(q, ROOT);
    let (f, w) = walk(c, me, root, &["a"]).unwrap();
    let f = f.unwrap();
    assert_eq!(w.qids(), &[FILE]);
    assert_eq!(open(c, me, f, 0), Ok((FILE, 0)));
    assert_eq!(read(c, me, f, 1, 100).unwrap(), b"ello");
    assert_eq!(stat(c, me, f).unwrap().qid, FILE);
    assert_eq!(clunk(c, me, f), Ok(()));
    assert_eq!(clunk(c, me, f), Err(MTOS_ERR_NOT_FOUND));

    // A partial walk binds nothing; a failed first step is an error.
    let (f, w) = walk(c, me, root, &["a", "b"]).unwrap();
    assert_eq!((f, w.nwqid), (None, 1));
    assert_eq!(walk(c, me, root, &["b"]).unwrap_err(), MTOS_ERR_NOT_FOUND);
    // Remove clunks even when the server refuses.
    let (f, _) = walk(c, me, root, &[]).unwrap();
    assert_eq!(remove(c, me, f.unwrap()), Err(MTOS_ERR_ACCESS));
    let st = STATE.lock();
    assert_eq!(st.chans[&c.0].fids.len(), 1);
}

struct Never;

impl Endpoint for Never {
    fn request(&self, _: ChannelId, _: ReqCtx, _: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

fn bare() -> Chan {
    Chan {
        ep: Arc::new(Never),
        msize: DEFAULT_MSIZE,
        fids: BTreeMap::new(),
        next_fid: 0,
        tags: BTreeMap::new(),
        next_tag: 0,
        ctags: BTreeMap::new(),
        cfids: BTreeMap::new(),
        dtags: BTreeMap::new(),
    }
}

fn reply_bytes(tag: u16, m: &Msg) -> Vec<u8> {
    encode_vec(tag, m, DEFAULT_MSIZE).unwrap()
}

#[test]
fn flush_settles_old_tag_first() {
    let mut c = bare();
    let mut bounce = BTreeMap::new();
    c.tags.insert(5, Pending { kind: Kind::Async { tid: 1, ctag: 9, op: MTOS_OP_READ, user_data: 77, dest: 0 }, flushing: None });
    c.ctags.insert((1, 9), 5);
    let flag = Arc::new(AtomicU32::new(0));
    c.tags.insert(6, Pending { kind: Kind::Sync { done: flag.clone(), reply: None }, flushing: Some(5) });

    let done = c.deliver(reply_bytes(6, &Msg::Rflush), &mut bounce).unwrap();
    assert_eq!(done.len(), 2);
    match &done[0] {
        Done::Complete(1, comp) => assert_eq!((comp.tag, comp.status, comp.user_data), (9, MTOS_ERR_CANCELLED, 77)),
        _ => panic!("old tag not settled first"),
    }
    assert!(matches!(done[1], Done::Wake(_)));
    assert!(c.ctags.is_empty());
    // The server's late reply to the flushed request is dropped.
    let late = c.deliver(reply_bytes(5, &Msg::Rread { data: b"x" }), &mut bounce).unwrap();
    assert!(late.is_empty() && bounce.is_empty());
}

#[test]
fn async_read_bounces() {
    let mut c = bare();
    let mut bounce = BTreeMap::new();
    c.tags.insert(2, Pending { kind: Kind::Async { tid: 8, ctag: 1, op: MTOS_OP_READ, user_data: 5, dest: 0x1000 }, flushing: None });
    let done = c.deliver(reply_bytes(2, &Msg::Rread { data: b"abc" }), &mut bounce).unwrap();
    match &done[..] {
        [Done::Complete(8, comp)] => assert_eq!((comp.status, comp.bytes), (MTOS_OK, 3)),
        _ => panic!("no completion"),
    }
    let b = bounce.remove(&(8, 1)).unwrap();
    assert_eq!((&b.data[..], b.dest), (&b"abc"[..], 0x1000));

    // A malformed reply becomes an error completion, not a hang.
    c.tags.insert(3, Pending { kind: Kind::Async { tid: 8, ctag: 2, op: MTOS_OP_WRITE, user_data: 0, dest: 0 }, flushing: None });
    let mut bad = reply_bytes(3, &Msg::Rwrite { count: 1 });
    bad.push(0);
    let done = c.deliver(bad, &mut bounce).unwrap();
    assert!(matches!(&done[..], [Done::Complete(8, comp)] if comp.status == MTOS_ERR_BAD_FORMAT));
}

// A driver speaking raw messages with its own fids and tags.
#[test]
fn client_fids_and_tags() {
    let c = chan(DEFAULT_MSIZE);
    // The kernel's root fid takes server fid 0, as a driver's fid 0 would.
    let (root, _) = attach(c, KERNEL, b"").unwrap();
    let got = Arc::new(std::sync::Mutex::new(std::vec::Vec::new()));
    let g = got.clone();
    let done: Reply = Arc::new(move |r| g.lock().unwrap().push(r));
    let drv = ClientId(1 << 63);
    let send = |tag: u16, m: &Msg| send_client(c, drv, &reply_bytes(tag, m), done.clone());
    let last = || {
        let r = got.lock().unwrap().pop().unwrap();
        let (h, m) = decode(&r, DEFAULT_MSIZE).unwrap();
        (h.tag, std::format!("{m:?}"))
    };

    send(1, &Msg::Tattach { fid: 0, args: b"" }).unwrap();
    assert!(last().1.starts_with("Rattach"));
    send(2, &twalk(0, 5, &["a"]).unwrap()).unwrap();
    assert_eq!(last().0, 2);
    send(3, &Msg::Tread { fid: 5, offset: 0, count: 10 }).unwrap();
    assert_eq!(last(), (3, std::format!("{:?}", Msg::Rread { data: b"hello" })));
    // A failed walk leaves new_fid free; unknown fids never leave.
    send(4, &twalk(0, 6, &["b"]).unwrap()).unwrap();
    assert!(last().1.starts_with("Rerror"));
    assert_eq!(send(5, &Msg::Tread { fid: 6, offset: 0, count: 1 }), Err(MTOS_ERR_NOT_FOUND));
    send(6, &Msg::Tflush { old_tag: 99 }).unwrap();
    assert_eq!(last(), (6, std::format!("{:?}", Msg::Rflush)));
    assert_eq!(open_fids(c), 3);
    send(7, &Msg::Tclunk { fid: 5 }).unwrap();
    assert_eq!(open_fids(c), 2);
    clunk_client(c, drv);
    assert_eq!(open_fids(c), 1);
    assert_eq!(read(c, KERNEL, root, 0, 1).unwrap_err(), MTOS_ERR_UNSUPPORTED);
}
