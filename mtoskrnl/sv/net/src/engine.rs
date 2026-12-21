// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The TCP/IP stack behind \net\ (Option Y, 24A): NetEngine, so smoltcp
//! can be swapped out, and SmoltcpEngine: net 0 a 127.0.0.1/8 loopback
//! interface, then an Ethernet interface per NIC attached, each with its
//! own sockets. A conversation lives on the net its destination is
//! reached through; an announced one listens on every net.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};

use base_abi::{
    MTOS_ERR_BROKEN_PIPE, MTOS_ERR_BUSY, MTOS_ERR_INVALID_ARG, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED,
    MTOS_ERR_WOULD_BLOCK, MtStatus,
};
use smoltcp::iface::{Config, Interface, PollResult, SocketHandle, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Loopback, Medium};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint};

pub type Sock = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Proto {
    Tcp,
    Udp,
}

pub const LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
pub const PREFIX: u8 = 8;
pub const MTU: usize = 65535;
/// An Ethernet frame without its FCS, header included.
pub const ETHER_MTU: usize = 1514;
// Shorter frames are padded to this, as the wire wants.
const ETHER_MIN: usize = 60;

/// One interface's settings, for \net\ipifc and \net\iproute.
pub struct Ifc {
    pub addr: Option<(Ipv4Addr, u8)>,
    pub gw: Option<Ipv4Addr>,
    pub mtu: usize,
}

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
    /// A new Ethernet interface with hardware address mac: its net.
    fn attach(&mut self, mac: [u8; 6]) -> usize;
    /// Gives net its address and, if it has one, the default gateway.
    fn add(&mut self, net: usize, addr: Ipv4Addr, prefix: u8, gw: Option<Ipv4Addr>) -> Result<(), MtStatus>;
    /// A frame that came in on net.
    fn input(&mut self, net: usize, frame: &[u8]);
    /// The next frame net is to send.
    fn output(&mut self, net: usize) -> Option<Vec<u8>>;
    fn ifc(&self, net: usize) -> Option<Ifc>;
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
// Frames an Ethernet interface holds each way before it drops or stalls.
const QUEUE: usize = 64;

// A net and one of its sockets.
type At = (usize, SocketHandle);

struct Entry {
    proto: Proto,
    // Its socket; an announced one has one per net, the first on net 0.
    hs: Vec<At>,
    // udp: where connect sends.
    remote: Option<SocketAddrV4>,
    // The announced port, and for tcp the connections made to it.
    port: Option<u16>,
    q: VecDeque<At>,
}

/// An Ethernet interface's frames: those the driver delivered, those
/// waiting to go to it.
#[derive(Default)]
struct Ether {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

struct EtherRx(Vec<u8>);
struct EtherTx<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::RxToken for EtherRx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for EtherTx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0; len.max(ETHER_MIN)];
        let r = f(&mut b[..len]);
        self.0.push_back(b);
        r
    }
}

impl phy::Device for Ether {
    type RxToken<'a> = EtherRx;
    type TxToken<'a> = EtherTx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(EtherRx, EtherTx<'_>)> {
        let f = self.rx.pop_front()?;
        Some((EtherRx(f), EtherTx(&mut self.tx)))
    }

    fn transmit(&mut self, _: Instant) -> Option<EtherTx<'_>> {
        (self.tx.len() < QUEUE).then_some(EtherTx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = ETHER_MTU;
        c
    }
}

enum Dev {
    Lo(Loopback),
    Ether(Ether),
}

struct Net {
    dev: Dev,
    iface: Interface,
    set: SocketSet<'static>,
    gw: Option<Ipv4Addr>,
}

impl Net {
    fn poll(&mut self, now: Instant) -> PollResult {
        match &mut self.dev {
            Dev::Lo(d) => self.iface.poll(now, d, &mut self.set),
            Dev::Ether(d) => self.iface.poll(now, d, &mut self.set),
        }
    }

    fn addr(&self) -> Option<(Ipv4Addr, u8)> {
        self.iface
            .ip_addrs()
            .iter()
            .map(|c| match c.address() {
                IpAddress::Ipv4(a) => (a, c.prefix_len()),
            })
            .next()
    }

    // Whether to is on this net's own link.
    fn holds(&self, to: Ipv4Addr) -> bool {
        self.iface.ip_addrs().iter().any(|c| c.contains_addr(&IpAddress::Ipv4(to)))
    }
}

pub struct SmoltcpEngine {
    nets: Vec<Net>,
    socks: BTreeMap<Sock, Entry>,
    next: Sock,
    port: u16,
    now: u64,
    // Closed tcp sockets finishing, with their deadlines.
    dying: Vec<(At, u64)>,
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

fn udp_socket() -> udp::Socket<'static> {
    let buf = || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; UDP_PACKETS], vec![0; UDP_BUF]);
    udp::Socket::new(buf(), buf())
}

impl SmoltcpEngine {
    fn entry(&self, s: Sock) -> Result<&Entry, MtStatus> {
        self.socks.get(&s).ok_or(MTOS_ERR_NOT_FOUND)
    }

    fn add_sock(&mut self, at: At, proto: Proto) -> Sock {
        let s = self.next;
        self.next += 1;
        self.socks.insert(s, Entry { proto, hs: vec![at], remote: None, port: None, q: VecDeque::new() });
        s
    }

    fn ephemeral(&mut self) -> u16 {
        let p = self.port;
        self.port = if p == u16::MAX { EPHEMERAL } else { p + 1 };
        p
    }

    fn tcp(&mut self, (n, h): At) -> &mut tcp::Socket<'static> {
        self.nets[n].set.get_mut::<tcp::Socket>(h)
    }

    fn udp(&mut self, (n, h): At) -> &mut udp::Socket<'static> {
        self.nets[n].set.get_mut::<udp::Socket>(h)
    }

    fn socket(&mut self, n: usize, p: Proto) -> At {
        let set = &mut self.nets[n].set;
        let h = match p {
            Proto::Tcp => set.add(tcp_socket()),
            Proto::Udp => set.add(udp_socket()),
        };
        (n, h)
    }

    // An announced socket's socket on net n.
    fn bound(&mut self, n: usize, p: Proto, port: u16) -> Result<At, MtStatus> {
        let at = self.socket(n, p);
        let r = match p {
            Proto::Tcp => self.tcp(at).listen(port).map_err(|_| MTOS_ERR_BUSY),
            Proto::Udp => self.udp(at).bind(port).map_err(|_| MTOS_ERR_BUSY),
        };
        if r.is_err() {
            self.nets[n].set.remove(at.1);
        }
        r.map(|_| at)
    }

    // The net a packet to `to` leaves by: loopback, the net whose link
    // holds it, else one with a gateway.
    fn route(&self, to: Ipv4Addr) -> Result<usize, MtStatus> {
        if to.is_loopback() {
            return Ok(0);
        }
        let nets = || self.nets.iter().enumerate().skip(1);
        nets()
            .find(|(_, n)| n.holds(to))
            .or_else(|| nets().find(|(_, n)| n.gw.is_some()))
            .map(|(i, _)| i)
            .ok_or(MTOS_ERR_NOT_FOUND)
    }

    // Gives announced sockets one on every net, moves listeners that got
    // a connection to their backlog with a new listener in their place,
    // and finishes closed sockets.
    fn maintain(&mut self) {
        let mut work = Vec::new();
        for (&s, e) in &self.socks {
            let Some(port) = e.port else {
                continue;
            };
            for (n, net) in self.nets.iter().enumerate() {
                match e.hs.iter().find(|at| at.0 == n) {
                    None => work.push((s, n, port, None)),
                    Some(&at) if e.proto == Proto::Tcp && e.q.len() < BACKLOG => {
                        if !net.set.get::<tcp::Socket>(at.1).is_listening() {
                            work.push((s, n, port, Some(at)));
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        for (s, n, port, old) in work {
            let Some(p) = self.socks.get(&s).map(|e| e.proto) else {
                continue;
            };
            let Ok(at) = self.bound(n, p, port) else {
                continue;
            };
            let Some(e) = self.socks.get_mut(&s) else {
                continue;
            };
            match old {
                None => e.hs.push(at),
                Some(old) => {
                    e.q.push_back(old);
                    if let Some(h) = e.hs.iter_mut().find(|h| **h == old) {
                        *h = at;
                    }
                }
            }
        }
        let now = self.now;
        let mut dying = core::mem::take(&mut self.dying);
        dying.retain(|&(at, deadline)| {
            if matches!(self.tcp(at).state(), tcp::State::Closed | tcp::State::TimeWait) {
                self.nets[at.0].set.remove(at.1);
                return false;
            }
            if now > deadline {
                self.tcp(at).abort();
            }
            true
        });
        self.dying = dying;
    }

    fn reap(&mut self, at: At) {
        self.tcp(at).close();
        self.dying.push((at, self.now.saturating_add(LINGER_NS)));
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
        let lo = Net { dev: Dev::Lo(dev), iface, set: SocketSet::new(Vec::new()), gw: None };
        SmoltcpEngine {
            nets: vec![lo],
            socks: BTreeMap::new(),
            next: 0,
            port: EPHEMERAL,
            now: now_ns,
            dying: Vec::new(),
        }
    }

    fn poll(&mut self, now_ns: u64) {
        self.now = self.now.max(now_ns);
        for n in 0..self.nets.len() {
            for _ in 0..POLL_ROUNDS {
                if self.nets[n].poll(instant(self.now)) == PollResult::None {
                    break;
                }
            }
        }
        self.maintain();
    }

    fn open(&mut self, p: Proto) -> Result<Sock, MtStatus> {
        let at = self.socket(0, p);
        Ok(self.add_sock(at, p))
    }

    fn connect(&mut self, s: Sock, to: SocketAddrV4) -> Result<(), MtStatus> {
        let (at, proto) = {
            let e = self.entry(s)?;
            if e.port.is_some() || e.remote.is_some() {
                return Err(MTOS_ERR_BUSY);
            }
            (e.hs[0], e.proto)
        };
        let n = self.route(*to.ip())?;
        // A socket not yet used moves to the net it is to talk on.
        let at = if at.0 == n {
            at
        } else {
            self.nets[at.0].set.remove(at.1);
            let new = self.socket(n, proto);
            self.socks.get_mut(&s).ok_or(MTOS_ERR_NOT_FOUND)?.hs[0] = new;
            new
        };
        let port = self.ephemeral();
        match proto {
            Proto::Tcp => {
                let net = &mut self.nets[n];
                let t = net.set.get_mut::<tcp::Socket>(at.1);
                t.connect(net.iface.context(), endpoint(to), port).map_err(|_| MTOS_ERR_INVALID_ARG)?;
            }
            Proto::Udp => {
                self.udp(at).bind(port).map_err(|_| MTOS_ERR_BUSY)?;
                self.socks.get_mut(&s).ok_or(MTOS_ERR_NOT_FOUND)?.remote = Some(to);
            }
        }
        Ok(())
    }

    fn announce(&mut self, s: Sock, port: u16) -> Result<(), MtStatus> {
        let e = self.entry(s)?;
        let (at, proto) = (e.hs[0], e.proto);
        if e.port.is_some() || e.remote.is_some() || port == 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        // Net 0's is the socket opened; maintain adds the other nets'.
        match proto {
            Proto::Tcp => self.tcp(at).listen(port).map_err(|_| MTOS_ERR_BUSY)?,
            Proto::Udp => self.udp(at).bind(port).map_err(|_| MTOS_ERR_BUSY)?,
        }
        self.socks.get_mut(&s).ok_or(MTOS_ERR_NOT_FOUND)?.port = Some(port);
        self.maintain();
        Ok(())
    }

    fn accept(&mut self, s: Sock) -> Option<Sock> {
        loop {
            let at = *self.socks.get(&s)?.q.front()?;
            match self.tcp(at).state() {
                tcp::State::SynReceived => return None,
                tcp::State::Closed => {
                    self.nets[at.0].set.remove(at.1);
                    self.socks.get_mut(&s)?.q.pop_front();
                }
                _ => {
                    self.socks.get_mut(&s)?.q.pop_front();
                    return Some(self.add_sock(at, Proto::Tcp));
                }
            }
        }
    }

    fn recv(&mut self, s: Sock, out: &mut [u8]) -> Result<usize, MtStatus> {
        let e = self.entry(s)?;
        let (hs, remote) = (e.hs.clone(), e.remote);
        match e.proto {
            Proto::Tcp if e.port.is_some() => Err(MTOS_ERR_INVALID_ARG),
            Proto::Tcp => {
                let t = self.tcp(hs[0]);
                if t.can_recv() {
                    return t.recv_slice(out).map_err(|_| MTOS_ERR_BROKEN_PIPE);
                }
                if t.may_recv() || matches!(t.state(), tcp::State::SynSent | tcp::State::SynReceived) {
                    return Err(MTOS_ERR_WOULD_BLOCK);
                }
                Ok(0)
            }
            Proto::Udp => {
                let mut open = false;
                for at in hs {
                    let u = self.udp(at);
                    while let Ok((d, meta)) = u.recv() {
                        if remote.is_some_and(|r| v4(meta.endpoint) != Some(r)) {
                            continue;
                        }
                        let n = d.len().min(out.len());
                        out[..n].copy_from_slice(&d[..n]);
                        return Ok(n);
                    }
                    open |= u.is_open();
                }
                if !open {
                    return Ok(0);
                }
                Err(MTOS_ERR_WOULD_BLOCK)
            }
        }
    }

    fn send(&mut self, s: Sock, data: &[u8]) -> Result<usize, MtStatus> {
        let e = self.entry(s)?;
        let (at, remote) = (e.hs[0], e.remote);
        match e.proto {
            Proto::Tcp if e.port.is_some() => Err(MTOS_ERR_INVALID_ARG),
            Proto::Tcp => {
                let t = self.tcp(at);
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
                match self.udp(at).send_slice(data, endpoint(to)) {
                    Ok(()) => Ok(data.len()),
                    Err(udp::SendError::BufferFull) => Err(MTOS_ERR_WOULD_BLOCK),
                    Err(_) => Err(MTOS_ERR_INVALID_ARG),
                }
            }
        }
    }

    fn hangup(&mut self, s: Sock) {
        if let Some(e) = self.socks.get(&s)
            && e.proto == Proto::Tcp
            && e.port.is_none()
        {
            let at = e.hs[0];
            self.tcp(at).abort();
        }
    }

    fn close(&mut self, s: Sock) {
        let Some(e) = self.socks.remove(&s) else {
            return;
        };
        match e.proto {
            Proto::Udp => {
                for (n, h) in e.hs {
                    self.nets[n].set.remove(h);
                }
            }
            Proto::Tcp => {
                for at in e.q {
                    self.tcp(at).abort();
                    self.dying.push((at, self.now));
                }
                for at in e.hs {
                    self.reap(at);
                }
            }
        }
    }

    fn local(&self, s: Sock) -> Option<SocketAddrV4> {
        let e = self.socks.get(&s)?;
        let (n, h) = e.hs[0];
        let set = &self.nets[n].set;
        let l: IpListenEndpoint = match e.proto {
            Proto::Tcp => {
                let t = set.get::<tcp::Socket>(h);
                match t.local_endpoint() {
                    Some(ep) => return v4(ep),
                    None => t.listen_endpoint(),
                }
            }
            Proto::Udp => set.get::<udp::Socket>(h).endpoint(),
        };
        let a = match l.addr {
            Some(IpAddress::Ipv4(a)) => a,
            None => Ipv4Addr::UNSPECIFIED,
        };
        Some(SocketAddrV4::new(a, l.port))
    }

    fn remote(&self, s: Sock) -> Option<SocketAddrV4> {
        let e = self.socks.get(&s)?;
        let (n, h) = e.hs[0];
        match e.proto {
            Proto::Tcp => self.nets[n].set.get::<tcp::Socket>(h).remote_endpoint().and_then(v4),
            Proto::Udp => e.remote,
        }
    }

    fn status(&self, s: Sock) -> String {
        let Some(e) = self.socks.get(&s) else {
            return String::from("CLOSED");
        };
        let (n, h) = e.hs[0];
        let set = &self.nets[n].set;
        match e.proto {
            Proto::Tcp => set.get::<tcp::Socket>(h).state().to_string(),
            Proto::Udp if set.get::<udp::Socket>(h).is_open() => String::from("OPEN"),
            Proto::Udp => String::from("CLOSED"),
        }
    }

    fn attach(&mut self, mac: [u8; 6]) -> usize {
        let mut dev = Ether::default();
        let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        cfg.random_seed = self.now ^ u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0]);
        let iface = Interface::new(cfg, &mut dev, instant(self.now));
        self.nets.push(Net { dev: Dev::Ether(dev), iface, set: SocketSet::new(Vec::new()), gw: None });
        self.maintain();
        self.nets.len() - 1
    }

    fn add(&mut self, net: usize, addr: Ipv4Addr, prefix: u8, gw: Option<Ipv4Addr>) -> Result<(), MtStatus> {
        let n = self.nets.get_mut(net).filter(|_| net != 0).ok_or(MTOS_ERR_NOT_FOUND)?;
        if prefix > 32 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        n.iface.update_ip_addrs(|a| {
            a.clear();
            let _ = a.push(IpCidr::new(IpAddress::Ipv4(addr), prefix));
        });
        n.iface.routes_mut().remove_default_ipv4_route();
        if let Some(g) = gw {
            n.iface.routes_mut().add_default_ipv4_route(g).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        }
        n.gw = gw;
        Ok(())
    }

    fn input(&mut self, net: usize, frame: &[u8]) {
        if let Some(Net { dev: Dev::Ether(d), .. }) = self.nets.get_mut(net)
            && d.rx.len() < QUEUE
        {
            d.rx.push_back(frame.to_vec());
        }
    }

    fn output(&mut self, net: usize) -> Option<Vec<u8>> {
        match self.nets.get_mut(net) {
            Some(Net { dev: Dev::Ether(d), .. }) => d.tx.pop_front(),
            _ => None,
        }
    }

    fn ifc(&self, net: usize) -> Option<Ifc> {
        let n = self.nets.get(net)?;
        let mtu = if net == 0 { MTU } else { ETHER_MTU };
        Some(Ifc { addr: n.addr(), gw: n.gw, mtu })
    }
}
