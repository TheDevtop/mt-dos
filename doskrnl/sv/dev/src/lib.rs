// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \dev\: null, zero and cons. Writes to cons go to the early console.
//! Reads get what was typed, cooked: echoed, backspace edits, Enter ends
//! a line and a read returns at most one line, ^D on an empty line is end
//! of file. Typed bytes arrive through input().

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_IS_DIR, DOS_ERR_NOT_FOUND, DOS_ERR_WOULD_BLOCK, DosStatus};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read};
use doskrnl_hal_core::EarlyConsole;
use doskrnl_msg::{Endpoint, Served};

// The longest line cons holds; more is dropped until Enter.
const LINE_MAX: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root = 0,
    Cons = 1,
    Null = 2,
    Zero = 3,
}

const FILES: [(&str, Node); 3] = [("cons", Node::Cons), ("null", Node::Null), ("zero", Node::Zero)];

impl Node {
    fn qid(self) -> Qid {
        let kind = if self == Node::Root { QID_DIR } else { QID_FILE };
        Qid { kind, version: 0, path: self as u64 }
    }

    fn stat(self, name: &str) -> Stat {
        let mut s = Stat::new(self.qid(), STAT_READ | STAT_WRITE, 0, 0);
        let _ = s.set_name(name);
        s
    }
}

pub struct Dev {
    con: Option<&'static dyn EarlyConsole>,
    // The line being typed, then complete lines waiting to be read.
    line: Vec<u8>,
    ready: VecDeque<u8>,
    eof: bool,
    fids: BTreeMap<u32, Node>,
}

static DEV: Served<Dev> = Served::new(Dev::new());

/// The endpoint for \dev\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&DEV)
}

pub fn set_console(c: &'static dyn EarlyConsole) {
    DEV.with(|d| d.con = Some(c));
}

/// Bytes typed at the console, from COM1 now and \srv\kbd0 later (22B).
pub fn input(b: &[u8]) {
    DEV.with(|d| d.input(b));
}

impl Dev {
    pub const fn new() -> Dev {
        Dev { con: None, line: Vec::new(), ready: VecDeque::new(), eof: false, fids: BTreeMap::new() }
    }

    fn echo(&self, b: &[u8]) {
        if let Some(c) = self.con {
            c.write(b);
        }
    }

    pub fn input(&mut self, b: &[u8]) {
        for &c in b {
            match c {
                b'\r' | b'\n' => {
                    self.line.push(b'\n');
                    self.echo(b"\n");
                    self.ready.extend(self.line.drain(..));
                }
                0x08 | 0x7f => {
                    // A whole UTF-8 character goes.
                    let mut gone = false;
                    while let Some(x) = self.line.pop() {
                        gone = true;
                        if x & 0xC0 != 0x80 {
                            break;
                        }
                    }
                    if gone {
                        self.echo(b"\x08 \x08");
                    }
                }
                0x04 if self.line.is_empty() => self.eof = true,
                0x04 => self.ready.extend(self.line.drain(..)),
                b'\t' | 0x20.. if self.line.len() < LINE_MAX => {
                    self.line.push(c);
                    self.echo(&[c]);
                }
                _ => {}
            }
        }
    }

    fn read_cons(&mut self, out: &mut [u8]) -> Result<usize, DosStatus> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.ready.is_empty() {
            if self.eof {
                self.eof = false;
                return Ok(0);
            }
            return Err(DOS_ERR_WOULD_BLOCK);
        }
        let mut n = 0;
        while n < out.len() {
            let Some(c) = self.ready.pop_front() else {
                break;
            };
            out[n] = c;
            n += 1;
            if c == b'\n' {
                break;
            }
        }
        Ok(n)
    }

    fn fid(&self, fid: u32) -> Result<Node, DosStatus> {
        self.fids.get(&fid).copied().ok_or(DOS_ERR_NOT_FOUND)
    }
}

impl Default for Dev {
    fn default() -> Dev {
        Dev::new()
    }
}

impl Server for Dev {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), DosStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, DosStatus> {
        self.fids.insert(fid, Node::Root);
        Ok(Node::Root.qid())
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), DosStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, DosStatus> {
        let mut at = self.fid(fid)?;
        let mut w = WalkResult::default();
        for n in wnames {
            let Some(&(_, f)) = FILES.iter().find(|(x, _)| x == n).filter(|_| at == Node::Root) else {
                break;
            };
            at = f;
            w.wqid[w.nwqid as usize] = f.qid();
            w.nwqid += 1;
        }
        if w.nwqid as usize == wnames.len() {
            self.fids.insert(new_fid, at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), DosStatus> {
        Ok((self.fid(fid)?.qid(), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, DosStatus> {
        match self.fid(fid)? {
            Node::Root => {
                let v: Vec<Stat> = FILES.iter().map(|&(n, f)| f.stat(n)).collect();
                dir_read(&v, offset, out)
            }
            Node::Cons => self.read_cons(out),
            Node::Null => Ok(0),
            Node::Zero => {
                out.fill(0);
                Ok(out.len())
            }
        }
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, DosStatus> {
        match self.fid(fid)? {
            Node::Root => Err(DOS_ERR_IS_DIR),
            Node::Cons => {
                self.echo(data);
                Ok(data.len())
            }
            Node::Null | Node::Zero => Ok(data.len()),
        }
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), DosStatus> {
        let f = self.fid(fid)?;
        *out = f.stat(FILES.iter().find(|&&(_, x)| x == f).map_or("", |&(n, _)| n));
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), DosStatus> {
        Err(DOS_ERR_ACCESS)
    }
    fn remove(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid);
        Err(DOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), DosStatus> {
        self.fids.remove(&fid).map(|_| ()).ok_or(DOS_ERR_NOT_FOUND)
    }
}

#[cfg(test)]
mod tests;
