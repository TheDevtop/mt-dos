// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The TCP/IP stack behind \net\ (Option Y, 24A): NetEngine, so smoltcp
//! can be swapped out, and SmoltcpEngine on a 127.0.0.1/8 loopback
//! interface until a NIC arrives.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};

use base_abi::{MTOS_ERR_BROKEN_PIPE, MTOS_ERR_BUSY, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MTOS_ERR_WOULD_BLOCK, MtStatus};
use smoltcp::iface::{Config, Interface, PollResult, SocketHandle, SocketSet};
use smoltcp::phy::{Loopback, Medium};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint};

pub type Sock = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Proto {
    Tcp,
    Udp,
}

pub const LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
pub const PREFIX: u8 = 8;
pub const MTU: usize = 65535;

pub trait NetEngine {
    fn new(now_ns: u64) -> Self
    where
        Self: Sized;
    /// Moves packets and timers along.
    fn poll(&mut self, now_ns: u64);
    fn open(&mut self, p: Proto) -> Result<Sock, MtStatus>;
    fn connect(&mut self, s: Sock, to: SocketAddrV4) -> Result<(), MtStatus>;
    /// tcp: listen on port; udp: take the datagrams sent to it.
    fn announce(&mut self, s: Sock, port: u16) -> Result<(), MtStatus>;
    /// A connection made to the announced tcp socket s, once one is.
    fn accept(&mut self, s: Sock) -> Option<Sock>;
    /// Data, Ok(0) at end of input, or MTOS_ERR_WOULD_BLOCK. A udp read is
    /// one datagram.
    fn recv(&mut self, s: Sock, out: &mut [u8]) -> Result<usize, MtStatus>;
    fn send(&mut self, s: Sock, data: &[u8]) -> Result<usize, MtStatus>;
    /// Breaks the connection now; s stays until close.
    fn hangup(&mut self, s: Sock);
    /// Lets go of s: tcp shuts down gracefully in the background.
    fn close(&mut self, s: Sock);
    fn local(&self, s: Sock) -> Option<SocketAddrV4>;
    fn remote(&self, s: Sock) -> Option<SocketAddrV4>;
    fn status(&self, s: Sock) -> String;
}

// Connections an announced tcp socket holds for listen.
const BACKLOG: usize = 8;
// How long a closed tcp socket may take to shut down before it is reset.
const LINGER_NS: u64 = 10_000_000_000;
const TCP_BUF: usize = 64 * 1024;
const UDP_BUF: usize = 64 * 1024;
const UDP_PACKETS: usize = 16;
const EPHEMERAL: u16 = 49152;
// Bounds the work of one poll: loopback turns every send into a receive.
const POLL_ROUNDS: usize = 32;

struct Entry {
    // For an announced tcp socket: its current listener.
    h: SocketHandle,
    proto: Proto,
    // udp: where connect sends.
    remote: Option<SocketAddrV4>,
    // tcp, announced: the port and the connections made to it.
    listen: Option<(u16, VecDeque<SocketHandle>)>,
}

pub struct SmoltcpEngine {
    dev: Loopback,
    iface: Interface,
    set: SocketSet<'static>,
    socks: BTreeMap<Sock, Entry>,
    next: Sock,
    port: u16,
    now: u64,
    // Closed tcp sockets finishing, with their deadlines.
    dying: Vec<(SocketHandle, u64)>,
}

fn instant(ns: u64) -> Instant {
    Instant::from_micros((ns / 1000) as i64)
}

fn v4(e: IpEndpoint) -> Option<SocketAddrV4> {
    match e.addr {
        IpAddress::Ipv4(a) => Some(SocketAddrV4::new(a, e.port)),
    }
}

fn endpoint(a: SocketAddrV4) -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(*a.ip()), a.port())
}

fn tcp_socket() -> tcp::Socket<'static> {
    let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; TCP_BUF]), tcp::SocketBuffer::new(vec![0; TCP_BUF]));
    s.set_ack_delay(Some(Duration::from_millis(10)));
    s
}

impl SmoltcpEngine {
    fn entry(&self, s: Sock) -> Result<&Entry, MtStatus> {
        self.socks.get(&s).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn add(&mut self, h: SocketHandle, proto: Proto) -> Sock {
        let s = self.next;
        self.next += 1;
        self.socks.insert(s, Entry { h, proto, remote: None, listen: None });
        s
    }

    fn ephemeral(&mut self) -> u16 {
        let p = self.port;
        self.port = if p == u16::MAX { EPHEMERAL } else { p + 1 };
        p
    }

    fn tcp(&mut self, h: SocketHandle) -> &mut tcp::Socket<'static> {
        self.set.get_mut::<tcp::Socket>(h)
    }

    fn listener(&mut self, port: u16) -> Result<SocketHandle, MtStatus> {
        let mut t = tcp_socket();
        t.listen(port).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        Ok(self.set.add(t))
    }

    // Moves listeners that got a connection to their backlog, with a new
    // listener in their place; finishes closed sockets.
    fn maintain(&mut self) {
        let mut moved = Vec::new();
        for (&s, e) in &self.socks {
            if let Some((port, q)) = &e.listen {
                if !self.set.get::<tcp::Socket>(e.h).is_listening() && q.len() < BACKLOG {
                    moved.push((s, *port));
                }
            }
        }
        for (s, port) in moved {
            let Ok(h) = self.listener(port) else {
                continue;
            };
            if let Some(Entry { h: old, listen: Some((_, q)), .. }) = self.socks.get_mut(&s) {
                q.push_back(*old);
                *old = h;
            }
        }
        let now = self.now;
        let mut dying = core::mem::take(&mut self.dying);
        dying.retain(|&(h, deadline)| {
            if matches!(self.tcp(h).state(), tcp::State::Closed | tcp::State::TimeWait) {
                self.set.remove(h);
                return false;
            }
            if now > deadline {
                self.tcp(h).abort();
            }
            true
        });
        self.dying = dying;
    }

    fn reap(&mut self, h: SocketHandle) {
        self.tcp(h).close();
        self.dying.push((h, self.now.saturating_add(LINGER_NS)));
    }
}

impl NetEngine for SmoltcpEngine {
    fn new(now_ns: u64) -> SmoltcpEngine {
        let mut dev = Loopback::new(Medium::Ip);
        let mut cfg = Config::new(HardwareAddress::Ip);
        cfg.random_seed = now_ns;
        let mut iface = Interface::new(cfg, &mut dev, instant(now_ns));
        iface.update_ip_addrs(|a| {
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(LOOPBACK), PREFIX));
        });
        SmoltcpEngine {
            dev,
            iface,
            set: SocketSet::new(Vec::new()),
            socks: BTreeMap::new(),
            next: 0,
            port: EPHEMERAL,
            now: now_ns,
            dying: Vec::new(),
        }
    }

    fn poll(&mut self, now_ns: u64) {
        self.now = self.now.max(now_ns);
        for _ in 0..POLL_ROUNDS {
            let r = self.iface.poll(instant(self.now), &mut self.dev, &mut self.set);
            self.maintain();
            if r == PollResult::None {
                break;
            }
        }
    }

    fn open(&mut self, p: Proto) -> Result<Sock, MtStatus> {
        let h = match p {
            Proto::Tcp => self.set.add(tcp_socket()),
            Proto::Udp => {
                let buf = || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; UDP_PACKETS], vec![0; UDP_BUF]);
                self.set.add(udp::Socket::new(buf(), buf()))
            }
        };
        Ok(self.add(h, p))
    }

    fn connect(&mut self, s: Sock, to: SocketAddrV4) -> Result<(), MtStatus> {
        let (h, proto) = {
            let e = self.entry(s)?;
            if e.listen.is_some() || e.remote.is_some() {
                return Err(MTOS_ERR_BUSY);
            }
            (e.h, e.proto)
        };
        let port = self.ephemeral();
        match proto {
            Proto::Tcp => {
                let cx = self.iface.context();
                let t = self.set.get_mut::<tcp::Socket>(h);
                t.connect(cx, endpoint(to), port).map_err(|_| MTOS_ERR_INVALID_ARG)?;
            }
            Proto::Udp => {
                let u = self.set.get_mut::<udp::Socket>(h);
                u.bind(port).map_err(|_| MTOS_ERR_BUSY)?;
                self.socks.get_mut(&s).ok_or(MTOS_ERR_NOT_FOUND)?.remote = Some(to);
            }
        }
        Ok(())
    }

    fn announce(&mut self, s: Sock, port: u16) -> Result<(), MtStatus> {
        let e = self.entry(s)?;
        let (h, proto) = (e.h, e.proto);
        if e.listen.is_some() || e.remote.is_some() || port == 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        match proto {
            Proto::Tcp => {
                self.tcp(h).listen(port).map_err(|_| MTOS_ERR_BUSY)?;
                self.socks.get_mut(&s).ok_or(MTOS_ERR_NOT_FOUND)?.listen = Some((port, VecDeque::new()));
            }
            Proto::Udp => {
                let u = self.set.get_mut::<udp::Socket>(h);
                u.bind(port).map_err(|_| MTOS_ERR_BUSY)?;
            }
        }
        Ok(())
    }

    fn accept(&mut self, s: Sock) -> Option<Sock> {
        loop {
            let h = *self.socks.get(&s)?.listen.as_ref()?.1.front()?;
            match self.tcp(h).state() {
                tcp::State::SynReceived => return None,
                tcp::State::Closed => {
                    self.set.remove(h);
                    self.socks.get_mut(&s)?.listen.as_mut()?.1.pop_front();
                }
                _ => {
                    self.socks.get_mut(&s)?.listen.as_mut()?.1.pop_front();
                    return Some(self.add(h, Proto::Tcp));
                }
            }
        }
    }

    fn recv(&mut self, s: Sock, out: &mut [u8]) -> Result<usize, MtStatus> {
        let e = self.entry(s)?;
        let (h, remote) = (e.h, e.remote);
        if e.listen.is_some() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        match e.proto {
            Proto::Tcp => {
                let t = self.tcp(h);
                if t.can_recv() {
                    return t.recv_slice(out).map_err(|_| MTOS_ERR_BROKEN_PIPE);
                }
                if t.may_recv() || matches!(t.state(), tcp::State::SynSent | tcp::State::SynReceived) {
                    return Err(MTOS_ERR_WOULD_BLOCK);
                }
                Ok(0)
            }
            Proto::Udp => {
                let u = self.set.get_mut::<udp::Socket>(h);
                while let Ok((d, meta)) = u.recv() {
                    if remote.is_some_and(|r| v4(meta.endpoint) != Some(r)) {
                        continue;
                    }
                    let n = d.len().min(out.len());
                    out[..n].copy_from_slice(&d[..n]);
                    return Ok(n);
                }
                if !u.is_open() {
                    return Ok(0);
                }
                Err(MTOS_ERR_WOULD_BLOCK)
            }
        }
    }

    fn send(&mut self, s: Sock, data: &[u8]) -> Result<usize, MtStatus> {
        let e = self.entry(s)?;
        let (h, remote) = (e.h, e.remote);
        if e.listen.is_some() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        match e.proto {
            Proto::Tcp => {
                let t = self.tcp(h);
                if matches!(t.state(), tcp::State::SynSent | tcp::State::SynReceived) {
                    return Err(MTOS_ERR_WOULD_BLOCK);
                }
                if !t.may_send() {
                    return Err(MTOS_ERR_BROKEN_PIPE);
                }
                if !t.can_send() {
                    return Err(MTOS_ERR_WOULD_BLOCK);
                }
                t.send_slice(data).map_err(|_| MTOS_ERR_BROKEN_PIPE)
            }
            Proto::Udp => {
                let to = remote.ok_or(MTOS_ERR_UNSUPPORTED)?;
                let u = self.set.get_mut::<udp::Socket>(h);
                match u.send_slice(data, endpoint(to)) {
                    Ok(()) => Ok(data.len()),
                    Err(udp::SendError::BufferFull) => Err(MTOS_ERR_WOULD_BLOCK),
                    Err(_) => Err(MTOS_ERR_INVALID_ARG),
                }
            }
        }
    }

    fn hangup(&mut self, s: Sock) {
        if let Some(&Entry { h, proto: Proto::Tcp, listen: None, .. }) = self.socks.get(&s) {
            self.tcp(h).abort();
        }
    }

    fn close(&mut self, s: Sock) {
        let Some(e) = self.socks.remove(&s) else {
            return;
        };
        match e.proto {
            Proto::Udp => {
                self.set.remove(e.h);
            }
            Proto::Tcp => {
                for h in e.listen.map(|(_, q)| q).unwrap_or_default() {
                    self.tcp(h).abort();
                    self.dying.push((h, self.now));
                }
                self.reap(e.h);
            }
        }
    }

    fn local(&self, s: Sock) -> Option<SocketAddrV4> {
        let e = self.socks.get(&s)?;
        let l: IpListenEndpoint = match e.proto {
            Proto::Tcp => {
                let t = self.set.get::<tcp::Socket>(e.h);
                match t.local_endpoint() {
                    Some(ep) => return v4(ep),
                    None => t.listen_endpoint(),
                }
            }
            Proto::Udp => self.set.get::<udp::Socket>(e.h).endpoint(),
        };
        let a = match l.addr {
            Some(IpAddress::Ipv4(a)) => a,
            None => Ipv4Addr::UNSPECIFIED,
        };
        Some(SocketAddrV4::new(a, l.port))
    }

    fn remote(&self, s: Sock) -> Option<SocketAddrV4> {
        let e = self.socks.get(&s)?;
        match e.proto {
            Proto::Tcp => self.set.get::<tcp::Socket>(e.h).remote_endpoint().and_then(v4),
            Proto::Udp => e.remote,
        }
    }

    fn status(&self, s: Sock) -> String {
        let Some(e) = self.socks.get(&s) else {
            return String::from("CLOSED");
        };
        match e.proto {
            Proto::Tcp => self.set.get::<tcp::Socket>(e.h).state().to_string(),
            Proto::Udp if self.set.get::<udp::Socket>(e.h).is_open() => String::from("OPEN"),
            Proto::Udp => String::from("CLOSED"),
        }
    }
}
