// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::MTOS_ERR_BROKEN_PIPE;
use base_proto::ClientId;

use super::*;

const CTX: ReqCtx = ReqCtx { client: ClientId(1), tag: 0 };

// A millisecond passes at every look.
fn clock() -> u64 {
    static T: AtomicU64 = AtomicU64::new(1);
    T.fetch_add(1_000_000, Ordering::Relaxed)
}

struct T {
    n: Net<SmoltcpEngine>,
    next: u32,
}

impl T {
    fn new() -> T {
        let mut n = Net::new(clock);
        n.attach(CTX, 0, b"").unwrap();
        T { n, next: 1 }
    }

    fn walk(&mut self, path: &[&str]) -> Result<u32, MtStatus> {
        let f = self.next;
        self.next += 1;
        match self.n.walk(CTX, 0, f, path)?.nwqid as usize {
            k if k == path.len() => Ok(f),
            _ => Err(MTOS_ERR_NOT_FOUND),
        }
    }

    fn open(&mut self, path: &[&str]) -> Result<u32, MtStatus> {
        let f = self.walk(path)?;
        self.n.open(CTX, f, 2)?;
        Ok(f)
    }

    fn read(&mut self, f: u32) -> Result<String, MtStatus> {
        let mut b = [0u8; 256];
        let k = self.n.read(CTX, f, 0, &mut b)?;
        Ok(String::from_utf8(b[..k].to_vec()).unwrap())
    }

    fn write(&mut self, f: u32, s: &str) -> Result<usize, MtStatus> {
        self.n.write(CTX, f, 0, s.as_bytes())
    }

    // A new conversation of proto: its number and ctl fid.
    fn clone(&mut self, proto: &str) -> (String, u32) {
        let c = self.open(&[proto, "clone"]).unwrap();
        (self.read(c).unwrap(), c)
    }

    // Reads data until some arrives, polling as the tick would.
    fn recv(&mut self, f: u32) -> Result<String, MtStatus> {
        for _ in 0..100 {
            match self.read(f) {
                Err(MTOS_ERR_WOULD_BLOCK) => self.n.engine().poll(clock()),
                r => return r,
            }
        }
        Err(MTOS_ERR_WOULD_BLOCK)
    }
}

#[test]
fn tables_and_cs() {
    let mut t = T::new();
    let f = t.open(&["ipifc"]).unwrap();
    assert_eq!(t.read(f).unwrap(), "0 lo 127.0.0.1/8 mtu 65535\n");
    let f = t.open(&["iproute"]).unwrap();
    assert_eq!(t.read(f).unwrap(), "127.0.0.0/8 lo\n");
    let cs = t.open(&["cs"]).unwrap();
    t.write(cs, "tcp!127.0.0.1!80").unwrap();
    assert_eq!(t.read(cs).unwrap(), "\\net\\tcp\\clone 127.0.0.1!80\n");
    t.write(cs, "udp!*!53").unwrap();
    assert_eq!(t.read(cs).unwrap(), "\\net\\udp\\clone 53\n");
    assert_eq!(t.write(cs, "tcp!example.com!80"), Err(MTOS_ERR_NOT_FOUND));

    let mut b = [0u8; 1024];
    let k = t.n.read(CTX, 0, 0, &mut b).unwrap();
    let mut names = std::vec::Vec::new();
    let mut at = 0;
    while at < k {
        let (s, len) = Stat::decode(&b[at..k]).unwrap();
        names.push(String::from(s.name()));
        at += len;
    }
    assert_eq!(names, ["arp", "cs", "ipifc", "iproute", "tcp", "udp"]);
}

#[test]
fn tcp_over_loopback() {
    let mut t = T::new();
    let (a, actl) = t.clone("tcp");
    t.write(actl, "announce *!7").unwrap();
    let listen = t.walk(&["tcp", &a, "listen"]).unwrap();
    assert_eq!(t.n.open(CTX, listen, 2), Err(MTOS_ERR_WOULD_BLOCK));

    let (c, cctl) = t.clone("tcp");
    assert_ne!(a, c);
    t.write(cctl, "connect 127.0.0.1!7").unwrap();
    t.n.engine().poll(clock());
    t.n.open(CTX, listen, 2).unwrap();
    let s = t.read(listen).unwrap();
    assert!(s != a && s != c);

    let cdata = t.open(&["tcp", &c, "data"]).unwrap();
    let sdata = t.open(&["tcp", &s, "data"]).unwrap();
    assert_eq!(t.write(cdata, "hello"), Ok(5));
    assert_eq!(t.recv(sdata).unwrap(), "hello");
    assert_eq!(t.write(sdata, "back"), Ok(4));
    assert_eq!(t.recv(cdata).unwrap(), "back");
    let st = t.open(&["tcp", &s, "status"]).unwrap();
    assert_eq!(t.read(st).unwrap(), "ESTABLISHED\n");
    let l = t.open(&["tcp", &s, "local"]).unwrap();
    assert_eq!(t.read(l).unwrap(), "127.0.0.1!7\n");

    // The client going ends the server's input.
    for f in [cctl, cdata] {
        t.n.clunk(CTX, f).unwrap();
    }
    assert_eq!(t.recv(sdata), Ok(String::new()));
    assert_eq!(t.walk(&["tcp", &c]), Err(MTOS_ERR_NOT_FOUND));
    let sctl = t.open(&["tcp", &s, "ctl"]).unwrap();
    t.write(sctl, "hangup").unwrap();
    assert_eq!(t.write(sdata, "x"), Err(MTOS_ERR_BROKEN_PIPE));
}

#[test]
fn udp_over_loopback() {
    let mut t = T::new();
    let (a, actl) = t.clone("udp");
    t.write(actl, "announce 9").unwrap();
    let adata = t.open(&["udp", &a, "data"]).unwrap();
    assert_eq!(t.write(adata, "x"), Err(base_abi::MTOS_ERR_UNSUPPORTED));

    let (c, cctl) = t.clone("udp");
    t.write(cctl, "connect 127.0.0.1!9").unwrap();
    let cdata = t.open(&["udp", &c, "data"]).unwrap();
    t.write(cdata, "one").unwrap();
    t.write(cdata, "two").unwrap();
    assert_eq!(t.recv(adata).unwrap(), "one");
    assert_eq!(t.recv(adata).unwrap(), "two");
    let r = t.open(&["udp", &c, "remote"]).unwrap();
    assert_eq!(t.read(r).unwrap(), "127.0.0.1!9\n");
    assert_eq!(t.write(cctl, "bogus"), Err(MTOS_ERR_INVALID_ARG));
}

// Two stacks, each with a NIC, wired together: one dials the other's
// announced port over Ethernet, ARP first.
#[test]
fn ethernet() {
    let (mut a, mut b) = (T::new(), T::new());
    a.n.nic("ether0", [2, 0, 0, 0, 0, 1]).unwrap();
    // An address given before the NIC is kept for it; b's comes after.
    let f = b.open(&["ipifc"]).unwrap();
    b.write(f, "add ether0 10.0.0.2/24").unwrap();
    b.n.nic("ether0", [2, 0, 0, 0, 0, 2]).unwrap();
    let f = a.open(&["ipifc"]).unwrap();
    a.write(f, "add ether0 10.0.0.1/24 10.0.0.254").unwrap();
    assert_eq!(a.read(f).unwrap(), "0 lo 127.0.0.1/8 mtu 65535\n1 ether0 10.0.0.1/24 mtu 1514\n");
    assert_eq!(a.write(f, "add ether0 10.0.0.1"), Err(MTOS_ERR_INVALID_ARG));
    let f = a.open(&["iproute"]).unwrap();
    assert_eq!(a.read(f).unwrap(), "127.0.0.0/8 lo\n10.0.0.0/24 ether0\n0.0.0.0/0 ether0 10.0.0.254\n");

    let (n, ctl) = b.clone("tcp");
    b.write(ctl, "announce 7").unwrap();
    let (m, dial) = a.clone("tcp");
    a.write(dial, "connect 10.0.0.2!7").unwrap();
    let wire = |a: &mut T, b: &mut T| {
        for _ in 0..50 {
            while let Some(f) = a.n.engine().output(1) {
                assert!(f.len() >= 60);
                b.n.engine().input(1, &f);
            }
            while let Some(f) = b.n.engine().output(1) {
                a.n.engine().input(1, &f);
            }
        }
    };
    wire(&mut a, &mut b);
    let l = b.open(&["tcp", &n, "listen"]).unwrap();
    let c = b.read(l).unwrap();
    let d = a.open(&["tcp", &m, "data"]).unwrap();
    a.write(d, "hello").unwrap();
    wire(&mut a, &mut b);
    let e = b.open(&["tcp", &c, "data"]).unwrap();
    assert_eq!(b.recv(e).unwrap(), "hello");
    let r = b.open(&["tcp", &c, "remote"]).unwrap();
    assert_eq!(b.read(r).unwrap(), "10.0.0.1!49152\n");
}
