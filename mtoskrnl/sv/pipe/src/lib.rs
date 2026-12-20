// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \pipe\: full-duplex anonymous stream pipes.
//!   new        opening it makes a pipe; reading it then gives the id
//!   <id>\a, b  the two ends: bytes written at one are read at the other
//! Attaching with "new" also makes a pipe, at its directory: that is how
//! MtPipe gets one without \pipe\ in the namespace.
//!
//! A read waits for data and is end of file once the other end is closed
//! (no fid open on it) or shut for writing, and drained. A write waits for
//! room and fails with MTOS_ERR_BROKEN_PIPE once the other end is closed or
//! shut for reading.
//!
//! An end can be posted (15A): the kernel then owns it, writes clients'
//! T-messages into it and takes the server's R-messages, written at the
//! other end, as replies on the posted channel.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT, MTOS_ERR_BROKEN_PIPE, MTOS_ERR_BUSY, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR,
    MTOS_ERR_NOT_FOUND, MTOS_ERR_WOULD_BLOCK, MtStatus,
};
use base_proto::{
    DEFAULT_MSIZE, HEADER_LEN, MAX_MSIZE, Msg, NO_TAG, OREAD, OWRITE, PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx,
    SHUT_READ, SHUT_WRITE, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, decode, dir_read, encode,
};
use mtoskrnl_msg::{self as msg, ChannelId, Endpoint, Served, rerror};

/// Bytes buffered per direction.
pub const CAP: usize = 64 * 1024;
// A posted end queues requests past CAP rather than drop them, up to this.
const POST_MAX: usize = 4 * MAX_MSIZE as usize;

struct Posted {
    end: usize,
    // Learnt from the Tversion that opens the channel.
    chan: Option<ChannelId>,
    // Tags forwarded and not yet answered: failed if the server goes.
    inflight: BTreeSet<u16>,
}

struct Pipe {
    // buf[e]: written at end e, to be read at the other.
    buf: [VecDeque<u8>; 2],
    // Open fids per end; a posting counts as one.
    open: [u32; 2],
    shut: [u8; 2],
    // Fids of any kind on the pipe: it goes when none are left.
    refs: u32,
    post: Option<Posted>,
}

impl Pipe {
    fn new() -> Pipe {
        Pipe { buf: [VecDeque::new(), VecDeque::new()], open: [0; 2], shut: [0; 2], refs: 0, post: None }
    }

    fn read(&mut self, e: usize, out: &mut [u8]) -> Result<usize, MtStatus> {
        let o = 1 - e;
        if out.is_empty() || self.shut[e] & SHUT_READ != 0 {
            return Ok(0);
        }
        if self.buf[o].is_empty() {
            if self.open[o] == 0 || self.shut[o] & SHUT_WRITE != 0 {
                return Ok(0);
            }
            return Err(MTOS_ERR_WOULD_BLOCK);
        }
        let n = self.buf[o].len().min(out.len());
        for (d, s) in out.iter_mut().zip(self.buf[o].drain(..n)) {
            *d = s;
        }
        Ok(n)
    }

    fn write(&mut self, e: usize, data: &[u8]) -> Result<usize, MtStatus> {
        let o = 1 - e;
        if self.open[o] == 0 || self.shut[o] & SHUT_READ != 0 || self.shut[e] & SHUT_WRITE != 0 {
            return Err(MTOS_ERR_BROKEN_PIPE);
        }
        if data.is_empty() {
            return Ok(0);
        }
        if self.post.as_ref().is_some_and(|q| q.end == o) {
            self.buf[e].extend(data);
            self.route(e)?;
            return Ok(data.len());
        }
        let n = CAP.saturating_sub(self.buf[e].len()).min(data.len());
        if n == 0 {
            return Err(MTOS_ERR_WOULD_BLOCK);
        }
        self.buf[e].extend(&data[..n]);
        Ok(n)
    }

    // Hands every whole message the server has written at e to the posted
    // channel as a reply.
    fn route(&mut self, e: usize) -> Result<(), MtStatus> {
        let Some(Posted { chan: Some(chan), inflight, .. }) = &mut self.post else {
            return Ok(());
        };
        let b = &mut self.buf[e];
        while b.len() >= HEADER_LEN {
            let size = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            if size < HEADER_LEN || size > MAX_MSIZE as usize {
                b.clear();
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            if b.len() < size {
                break;
            }
            let m: Vec<u8> = b.drain(..size).collect();
            inflight.remove(&u16::from_le_bytes([m[5], m[6]]));
            let _ = msg::reply(*chan, m);
        }
        Ok(())
    }

    fn close(&mut self, e: usize) {
        self.open[e] -= 1;
        if self.open[e] != 0 {
            return;
        }
        // The server's end: nobody will answer what is in flight.
        if let Some(Posted { end, chan: Some(chan), inflight }) = &mut self.post {
            if *end != e {
                for tag in core::mem::take(inflight) {
                    let _ = msg::reply(*chan, rerror(tag, MTOS_ERR_BROKEN_PIPE));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    // The clone file; Some once opened.
    New(Option<u64>),
    Dir(u64),
    End(u64, usize),
}

const ENDS: [&str; 2] = ["a", "b"];

impl Node {
    fn pipe(self) -> Option<u64> {
        match self {
            Node::New(Some(id)) | Node::Dir(id) | Node::End(id, _) => Some(id),
            _ => None,
        }
    }

    fn qid(self) -> Qid {
        match self {
            Node::Root => Qid { kind: QID_DIR, version: 0, path: 0 },
            Node::New(_) => Qid { kind: QID_FILE, version: 0, path: 1 },
            Node::Dir(id) => Qid { kind: QID_DIR, version: 0, path: id << 2 },
            Node::End(id, e) => Qid { kind: QID_FILE, version: 0, path: id << 2 | (e as u64 + 1) },
        }
    }

    fn stat(self) -> Stat {
        let name = match self {
            Node::Root => String::new(),
            Node::New(_) => String::from("new"),
            Node::Dir(id) => format!("{id}"),
            Node::End(_, e) => String::from(ENDS[e]),
        };
        let mut s = Stat::new(self.qid(), STAT_READ | STAT_WRITE, 0, 0);
        let _ = s.set_name(&name);
        s
    }
}

struct Fid {
    node: Node,
    // Some(mode) once open.
    mode: Option<u8>,
}

pub struct Pipes {
    pipes: BTreeMap<u64, Pipe>,
    fids: BTreeMap<u32, Fid>,
    next: u64,
}

static PIPES: Served<Pipes> = Served::new(Pipes::new());

/// The endpoint for \pipe\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&PIPES)
}

/// Posts the open end sfid (15A): the endpoint returned speaks base-proto
/// through it to whoever holds the other end.
pub fn post(sfid: u32) -> Result<Arc<dyn Endpoint>, MtStatus> {
    let id = PIPES.with(|s| s.post(sfid))?;
    Ok(Arc::new(Post(id)))
}

struct Post(u64);

impl Endpoint for Post {
    fn request(&self, chan: ChannelId, _: ReqCtx, req: &[u8]) -> Option<Vec<u8>> {
        // Answered here: the server is busy posting while the channel opens.
        if let Ok((_, Msg::Tversion { msize, .. })) = decode(req, MAX_MSIZE) {
            PIPES.with(|s| s.attach_post(self.0, chan));
            let mut b = vec![0; 64];
            let m = Msg::Rversion { msize: msize.min(DEFAULT_MSIZE), version: PROTO_VERSION };
            return Some(match encode(NO_TAG, &m, &mut b) {
                Ok(n) => b[..n].to_vec(),
                Err(e) => rerror(NO_TAG, e),
            });
        }
        let tag = u16::from_le_bytes([req[5], req[6]]);
        PIPES.with(|s| s.forward(self.0, tag, req)).err().map(|e| rerror(tag, e))
    }
}

impl Pipes {
    pub const fn new() -> Pipes {
        Pipes { pipes: BTreeMap::new(), fids: BTreeMap::new(), next: 1 }
    }

    fn make(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        self.pipes.insert(id, Pipe::new());
        id
    }

    fn fid(&self, fid: u32) -> Result<&Fid, MtStatus> {
        self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn pipe(&mut self, id: u64) -> Result<&mut Pipe, MtStatus> {
        self.pipes.get_mut(&id).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn add(&mut self, fid: u32, node: Node, mode: Option<u8>) {
        if let Some(p) = node.pipe().and_then(|id| self.pipes.get_mut(&id)) {
            p.refs += 1;
        }
        self.fids.insert(fid, Fid { node, mode });
    }

    fn drop_fid(&mut self, fid: u32) -> Result<(), MtStatus> {
        let f = self.fids.remove(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        let Some(id) = f.node.pipe() else {
            return Ok(());
        };
        let Some(p) = self.pipes.get_mut(&id) else {
            return Ok(());
        };
        if let (Node::End(_, e), Some(_)) = (f.node, f.mode) {
            p.close(e);
        }
        p.refs -= 1;
        if p.refs == 0 && p.post.is_none() {
            self.pipes.remove(&id);
        }
        Ok(())
    }

    // The open end fid is on: (pipe, end, mode).
    fn end(&self, fid: u32) -> Result<(u64, usize, u8), MtStatus> {
        match *self.fid(fid)? {
            Fid { node: Node::End(id, e), mode: Some(m) } => Ok((id, e, m)),
            Fid { node: Node::End(..), mode: None } => Err(MTOS_ERR_INVALID_ARG),
            _ => Err(MTOS_ERR_IS_DIR),
        }
    }

    pub fn post(&mut self, sfid: u32) -> Result<u64, MtStatus> {
        let (id, e, _) = self.end(sfid)?;
        let p = self.pipe(id)?;
        if p.post.is_some() {
            return Err(MTOS_ERR_BUSY);
        }
        p.post = Some(Posted { end: e, chan: None, inflight: BTreeSet::new() });
        p.open[e] += 1;
        Ok(id)
    }

    fn attach_post(&mut self, id: u64, chan: ChannelId) {
        if let Some(Pipe { post: Some(q), .. }) = self.pipes.get_mut(&id) {
            q.chan = Some(chan);
        }
    }

    // Queues a request for the server at the end opposite the posted one.
    fn forward(&mut self, id: u64, tag: u16, req: &[u8]) -> Result<(), MtStatus> {
        let p = self.pipes.get_mut(&id).ok_or(MTOS_ERR_BROKEN_PIPE)?;
        let Some(q) = &mut p.post else {
            return Err(MTOS_ERR_BROKEN_PIPE);
        };
        let (e, o) = (q.end, 1 - q.end);
        if p.open[o] == 0 || p.shut[o] & SHUT_READ != 0 {
            return Err(MTOS_ERR_BROKEN_PIPE);
        }
        if p.buf[e].len() + req.len() > POST_MAX {
            return Err(MTOS_ERR_BUSY);
        }
        q.inflight.insert(tag);
        p.buf[e].extend(req);
        Ok(())
    }
}

impl Default for Pipes {
    fn default() -> Pipes {
        Pipes::new()
    }
}

impl Server for Pipes {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, args: &[u8]) -> Result<Qid, MtStatus> {
        let node = match args {
            b"" => Node::Root,
            b"new" => Node::Dir(self.make()),
            _ => return Err(MTOS_ERR_INVALID_ARG),
        };
        self.add(fid, node, None);
        Ok(node.qid())
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut at = self.fid(fid)?.node;
        let mut w = WalkResult::default();
        for n in wnames {
            let next = match at {
                Node::Root if *n == "new" => Some(Node::New(None)),
                Node::Root => n.parse().ok().filter(|id| self.pipes.contains_key(id)).map(Node::Dir),
                Node::Dir(id) => ENDS.iter().position(|e| e == n).map(|e| Node::End(id, e)),
                _ => None,
            };
            let Some(next) = next else {
                break;
            };
            at = next;
            w.wqid[w.nwqid as usize] = at.qid();
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.add(new_fid, at, None);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, mode: u8) -> Result<(Qid, u32), MtStatus> {
        let f = self.fid(fid)?;
        if f.mode.is_some() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let node = match f.node {
            Node::New(None) => {
                let id = self.make();
                self.pipe(id)?.refs += 1;
                Node::New(Some(id))
            }
            Node::End(id, e) => {
                self.pipe(id)?.open[e] += 1;
                Node::End(id, e)
            }
            n => n,
        };
        self.fids.insert(fid, Fid { node, mode: Some(mode) });
        Ok((node.qid(), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let text = match self.fid(fid)?.node {
            Node::Root => {
                let mut v = vec![Node::New(None).stat()];
                v.extend(self.pipes.keys().map(|&id| Node::Dir(id).stat()));
                return dir_read(&v, offset, out);
            }
            Node::Dir(id) => return dir_read(&[Node::End(id, 0).stat(), Node::End(id, 1).stat()], offset, out),
            Node::New(Some(id)) => format!("{id}"),
            Node::New(None) => return Err(MTOS_ERR_INVALID_ARG),
            Node::End(..) => {
                let (id, e, mode) = self.end(fid)?;
                if mode & 3 == OWRITE {
                    return Err(MTOS_ERR_ACCESS);
                }
                return self.pipe(id)?.read(e, out);
            }
        };
        let b = &text.as_bytes()[(offset.min(text.len() as u64) as usize)..];
        let n = b.len().min(out.len());
        out[..n].copy_from_slice(&b[..n]);
        Ok(n)
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        let (id, e, mode) = self.end(fid)?;
        if mode & 3 == OREAD {
            return Err(MTOS_ERR_ACCESS);
        }
        self.pipe(id)?.write(e, data)
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = self.fid(fid)?.node.stat();
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.drop_fid(fid)?;
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.drop_fid(fid)
    }
    fn shutdown(&mut self, _: ReqCtx, fid: u32, how: u8) -> Result<(), MtStatus> {
        let (id, e, _) = self.end(fid)?;
        self.pipe(id)?.shut[e] |= how;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
