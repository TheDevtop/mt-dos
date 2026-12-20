// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! \net\: TCP/IP as files, after Plan 9 (24A).
//!   arp, iproute, ipifc   read-only tables
//!   cs                    write `tcp!127.0.0.1!80`, read `\net\tcp\clone 127.0.0.1!80`
//!   tcp\clone, udp\clone  opening one makes a conversation, at its ctl
//!   tcp\<n>\ctl           read: n; write: `connect a!p`, `announce *!p`, `hangup`
//!   tcp\<n>\data          the byte stream (udp: one datagram per read)
//!   tcp\<n>\listen        opening it waits for a call to an announced
//!                         conversation and gives the new one's ctl
//!   tcp\<n>\{local,remote,status}
//! A conversation lives while a fid is on it. An announced udp
//! conversation only receives: writing needs connect.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod engine;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};

use base_abi::{
    MTOS_ERR_ACCESS, MTOS_ERR_INVALID_ARG, MTOS_ERR_IS_DIR, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_WOULD_BLOCK,
    MtStatus,
};
use base_proto::{PROTO_VERSION, QID_DIR, QID_FILE, Qid, ReqCtx, STAT_READ, STAT_WRITE, Server, Stat, WalkResult, dir_read};
use mtoskrnl_msg::{Endpoint, Served};

pub use engine::{NetEngine, Proto, Sock, SmoltcpEngine};

use engine::{LOOPBACK, MTU, PREFIX};

// Conversations per protocol.
const CONV_MAX: u32 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Top {
    Arp,
    Cs,
    Ipifc,
    Iproute,
}

const TOPS: [(&str, Top); 4] = [("arp", Top::Arp), ("cs", Top::Cs), ("ipifc", Top::Ipifc), ("iproute", Top::Iproute)];
const PROTOS: [(&str, Proto); 2] = [("tcp", Proto::Tcp), ("udp", Proto::Udp)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Ctl,
    Data,
    Listen,
    Local,
    Remote,
    Status,
}

const PARTS: [(&str, Part); 6] = [
    ("ctl", Part::Ctl),
    ("data", Part::Data),
    ("listen", Part::Listen),
    ("local", Part::Local),
    ("remote", Part::Remote),
    ("status", Part::Status),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node {
    Root,
    Top(Top),
    Proto(Proto),
    Clone(Proto),
    Conv(Proto, u32),
    Part(Proto, u32, Part),
}

fn name<T: PartialEq + Copy>(table: &[(&'static str, T)], v: T) -> &'static str {
    table.iter().find(|&&(_, x)| x == v).map_or("", |&(n, _)| n)
}

fn pick<T: Copy>(table: &[(&'static str, T)], n: &str) -> Option<T> {
    table.iter().find(|&&(x, _)| x == n).map(|&(_, v)| v)
}

fn index<T: PartialEq + Copy>(table: &[(&'static str, T)], v: T) -> u64 {
    table.iter().position(|&(_, x)| x == v).unwrap_or(0) as u64
}

impl Node {
    fn conv(self) -> Option<(Proto, u32)> {
        match self {
            Node::Conv(p, n) | Node::Part(p, n, _) => Some((p, n)),
            _ => None,
        }
    }

    fn qid(self) -> Qid {
        let (kind, path) = match self {
            Node::Root => (QID_DIR, 0),
            Node::Top(t) => (QID_FILE, 1 + index(&TOPS, t)),
            Node::Proto(p) => (QID_DIR, 8 + index(&PROTOS, p)),
            Node::Clone(p) => (QID_FILE, 16 + index(&PROTOS, p)),
            Node::Conv(p, n) => (QID_DIR, (n as u64 + 1) << 8 | index(&PROTOS, p) << 4 | 0xF),
            Node::Part(p, n, x) => (QID_FILE, (n as u64 + 1) << 8 | index(&PROTOS, p) << 4 | index(&PARTS, x)),
        };
        Qid { kind, version: 0, path }
    }

    fn stat(self) -> Stat {
        let n = match self {
            Node::Root => String::new(),
            Node::Top(t) => String::from(name(&TOPS, t)),
            Node::Proto(p) => String::from(name(&PROTOS, p)),
            Node::Clone(_) => String::from("clone"),
            Node::Conv(_, n) => format!("{n}"),
            Node::Part(_, _, x) => String::from(name(&PARTS, x)),
        };
        let mode = match self {
            Node::Top(Top::Cs) | Node::Clone(_) | Node::Part(_, _, Part::Ctl | Part::Data | Part::Listen) => STAT_READ | STAT_WRITE,
            _ => STAT_READ,
        };
        let mut s = Stat::new(self.qid(), mode, 0, 0);
        let _ = s.set_name(&n);
        s
    }
}

fn text(s: &str, offset: u64, out: &mut [u8]) -> usize {
    let b = &s.as_bytes()[(offset.min(s.len() as u64) as usize)..];
    let n = b.len().min(out.len());
    out[..n].copy_from_slice(&b[..n]);
    n
}

fn addr(a: Option<SocketAddrV4>) -> String {
    let a = a.unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
    format!("{}!{}\n", a.ip(), a.port())
}

/// `127.0.0.1!80`.
fn parse_addr(s: &str) -> Result<SocketAddrV4, MtStatus> {
    let (ip, port) = s.split_once('!').ok_or(MTOS_ERR_INVALID_ARG)?;
    let ip: Ipv4Addr = ip.parse().map_err(|_| MTOS_ERR_INVALID_ARG)?;
    Ok(SocketAddrV4::new(ip, port.parse().map_err(|_| MTOS_ERR_INVALID_ARG)?))
}

/// `*!80` or `80`.
fn parse_port(s: &str) -> Result<u16, MtStatus> {
    s.strip_prefix("*!").unwrap_or(s).parse().map_err(|_| MTOS_ERR_INVALID_ARG)
}

/// cs: numeric `proto!host!port` only, host `*` for announcing.
fn lookup(q: &str) -> Result<String, MtStatus> {
    let mut it = q.trim().splitn(3, '!');
    let (Some(p), Some(host), Some(port)) = (it.next(), it.next(), it.next()) else {
        return Err(MTOS_ERR_INVALID_ARG);
    };
    if !PROTOS.iter().any(|&(n, _)| n == p) || port.parse::<u16>().is_err() {
        return Err(MTOS_ERR_NOT_FOUND);
    }
    if host == "*" {
        return Ok(format!("\\net\\{p}\\clone {port}\n"));
    }
    host.parse::<Ipv4Addr>().map_err(|_| MTOS_ERR_NOT_FOUND)?;
    Ok(format!("\\net\\{p}\\clone {host}!{port}\n"))
}

struct Fid {
    node: Node,
    // A cs fid: the answer to the last query written.
    cs: String,
}

struct Conv {
    sock: Sock,
    // Fids on the conversation: it ends when none are left.
    refs: u32,
}

pub struct Net<E> {
    clock: fn() -> u64,
    e: Option<E>,
    convs: BTreeMap<(Proto, u32), Conv>,
    fids: BTreeMap<u32, Fid>,
}

static NET: Served<Net<SmoltcpEngine>> = Served::new(Net::new(mtoskrnl_ke_ts::now));

/// The endpoint for \net\'s one channel.
pub fn endpoint() -> Arc<dyn Endpoint> {
    Arc::new(&NET)
}

/// Runs the stack's timers and wakes readers whose data has come: call
/// every few milliseconds.
pub fn tick() {
    NET.with(|n| {
        n.engine();
    });
}

impl<E: NetEngine> Net<E> {
    pub const fn new(clock: fn() -> u64) -> Net<E> {
        Net { clock, e: None, convs: BTreeMap::new(), fids: BTreeMap::new() }
    }

    // The engine, made on first use and brought up to now.
    fn engine(&mut self) -> &mut E {
        let now = (self.clock)();
        let e = self.e.get_or_insert_with(|| E::new(now));
        e.poll(now);
        e
    }

    fn fid(&self, fid: u32) -> Result<&Fid, MtStatus> {
        self.fids.get(&fid).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn sock(&self, p: Proto, n: u32) -> Result<Sock, MtStatus> {
        self.convs.get(&(p, n)).map(|c| c.sock).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn hold(&mut self, node: Node) {
        if let Some(c) = node.conv().and_then(|k| self.convs.get_mut(&k)) {
            c.refs += 1;
        }
    }

    fn release(&mut self, node: Node) {
        let Some(k) = node.conv() else {
            return;
        };
        let Some(c) = self.convs.get_mut(&k) else {
            return;
        };
        c.refs -= 1;
        if c.refs == 0 {
            let s = c.sock;
            self.convs.remove(&k);
            self.engine().close(s);
        }
    }

    // A new conversation of p for sock, held by nobody yet.
    fn conv(&mut self, p: Proto, sock: Sock) -> Result<u32, MtStatus> {
        let Some(n) = (0..CONV_MAX).find(|&n| !self.convs.contains_key(&(p, n))) else {
            self.engine().close(sock);
            return Err(MTOS_ERR_NO_MEM);
        };
        self.convs.insert((p, n), Conv { sock, refs: 0 });
        Ok(n)
    }

    fn ctl(&mut self, sock: Sock, data: &[u8]) -> Result<(), MtStatus> {
        let cmd = core::str::from_utf8(data).map_err(|_| MTOS_ERR_INVALID_ARG)?.trim();
        let (verb, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
        match verb {
            "connect" => {
                let to = parse_addr(arg.trim())?;
                self.engine().connect(sock, to)
            }
            "announce" => {
                let port = parse_port(arg.trim())?;
                self.engine().announce(sock, port)
            }
            "hangup" => {
                self.engine().hangup(sock);
                Ok(())
            }
            _ => Err(MTOS_ERR_INVALID_ARG),
        }
    }

    fn list(&self, node: Node) -> Vec<Stat> {
        match node {
            Node::Root => {
                let mut v: Vec<Stat> = TOPS.iter().map(|&(_, t)| Node::Top(t).stat()).collect();
                v.extend(PROTOS.iter().map(|&(_, p)| Node::Proto(p).stat()));
                v
            }
            Node::Proto(p) => {
                let mut v = Vec::from([Node::Clone(p).stat()]);
                v.extend(self.convs.keys().filter(|k| k.0 == p).map(|&(p, n)| Node::Conv(p, n).stat()));
                v
            }
            Node::Conv(p, n) => PARTS.iter().map(|&(_, x)| Node::Part(p, n, x).stat()).collect(),
            _ => Vec::new(),
        }
    }
}

impl<E: NetEngine> Server for Net<E> {
    fn version(&mut self, _: ReqCtx, msize: u32, _: &str) -> Result<(u32, &str), MtStatus> {
        Ok((msize, PROTO_VERSION))
    }
    fn attach(&mut self, _: ReqCtx, fid: u32, _: &[u8]) -> Result<Qid, MtStatus> {
        self.fids.insert(fid, Fid { node: Node::Root, cs: String::new() });
        Ok(Node::Root.qid())
    }
    fn flush(&mut self, _: ReqCtx, _: u16) -> Result<(), MtStatus> {
        Ok(())
    }
    fn walk(&mut self, _: ReqCtx, fid: u32, new_fid: u32, wnames: &[&str]) -> Result<WalkResult, MtStatus> {
        let mut at = self.fid(fid)?.node;
        let mut w = WalkResult::default();
        for n in wnames {
            let next = match at {
                Node::Root => pick(&TOPS, n).map(Node::Top).or_else(|| pick(&PROTOS, n).map(Node::Proto)),
                Node::Proto(p) if *n == "clone" => Some(Node::Clone(p)),
                Node::Proto(p) => n.parse().ok().filter(|&c| self.convs.contains_key(&(p, c))).map(|c| Node::Conv(p, c)),
                Node::Conv(p, c) => pick(&PARTS, n).map(|x| Node::Part(p, c, x)),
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
            self.fids.insert(new_fid, Fid { node: at, cs: String::new() });
            self.hold(at);
        }
        Ok(w)
    }
    fn open(&mut self, _: ReqCtx, fid: u32, _: u8) -> Result<(Qid, u32), MtStatus> {
        let old = self.fid(fid)?.node;
        let node = match old {
            Node::Clone(p) => {
                let s = self.engine().open(p)?;
                Node::Part(p, self.conv(p, s)?, Part::Ctl)
            }
            Node::Part(p, n, Part::Listen) => {
                let s = self.sock(p, n)?;
                let a = self.engine().accept(s).ok_or(MTOS_ERR_WOULD_BLOCK)?;
                Node::Part(p, self.conv(p, a)?, Part::Ctl)
            }
            n => n,
        };
        if node != old {
            self.hold(node);
            self.release(old);
            self.fids.insert(fid, Fid { node, cs: String::new() });
        }
        Ok((node.qid(), 0))
    }
    fn create(&mut self, _: ReqCtx, _: u32, _: &str, _: u8, _: u8) -> Result<(Qid, u32), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn read(&mut self, _: ReqCtx, fid: u32, offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
        let node = self.fid(fid)?.node;
        let s = match node {
            Node::Root | Node::Proto(_) | Node::Conv(..) => return dir_read(&self.list(node), offset, out),
            Node::Clone(_) => return Err(MTOS_ERR_INVALID_ARG),
            Node::Top(Top::Arp) => String::new(),
            Node::Top(Top::Cs) => self.fid(fid)?.cs.clone(),
            Node::Top(Top::Ipifc) => format!("0 lo {LOOPBACK}/{PREFIX} mtu {MTU}\n"),
            Node::Top(Top::Iproute) => {
                let net = Ipv4Addr::from(u32::from(LOOPBACK) & (u32::MAX << (32 - PREFIX)));
                format!("{net}/{PREFIX} lo\n")
            }
            Node::Part(_, n, Part::Ctl) => format!("{n}"),
            Node::Part(_, _, Part::Listen) => return Err(MTOS_ERR_INVALID_ARG),
            Node::Part(p, n, x) => {
                let s = self.sock(p, n)?;
                let e = self.engine();
                match x {
                    Part::Data => return e.recv(s, out),
                    Part::Local => addr(e.local(s)),
                    Part::Remote => addr(e.remote(s)),
                    _ => format!("{}\n", e.status(s)),
                }
            }
        };
        Ok(text(&s, offset, out))
    }
    fn write(&mut self, _: ReqCtx, fid: u32, _: u64, data: &[u8]) -> Result<usize, MtStatus> {
        match self.fid(fid)?.node {
            Node::Top(Top::Cs) => {
                let q = core::str::from_utf8(data).map_err(|_| MTOS_ERR_INVALID_ARG)?;
                let a = lookup(q)?;
                self.fids.get_mut(&fid).ok_or(MTOS_ERR_NOT_FOUND)?.cs = a;
                Ok(data.len())
            }
            Node::Part(p, n, Part::Ctl) => {
                let s = self.sock(p, n)?;
                self.ctl(s, data)?;
                Ok(data.len())
            }
            Node::Part(p, n, Part::Data) => {
                let s = self.sock(p, n)?;
                self.engine().send(s, data)
            }
            Node::Root | Node::Proto(_) | Node::Conv(..) => Err(MTOS_ERR_IS_DIR),
            _ => Err(MTOS_ERR_ACCESS),
        }
    }
    fn stat(&mut self, _: ReqCtx, fid: u32, out: &mut Stat) -> Result<(), MtStatus> {
        *out = self.fid(fid)?.node.stat();
        Ok(())
    }
    fn wstat(&mut self, _: ReqCtx, _: u32, _: &Stat) -> Result<(), MtStatus> {
        Err(MTOS_ERR_ACCESS)
    }
    fn remove(&mut self, ctx: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        self.clunk(ctx, fid)?;
        Err(MTOS_ERR_ACCESS)
    }
    fn clunk(&mut self, _: ReqCtx, fid: u32) -> Result<(), MtStatus> {
        let f = self.fids.remove(&fid).ok_or(MTOS_ERR_NOT_FOUND)?;
        self.release(f.node);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
