// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use base_proto::{ClientId, ORDWR, SHUT_WRITE};

use super::*;

const CTX: ReqCtx = ReqCtx { client: ClientId(1), tag: 0 };

// A fresh pipe as MtPipe makes it: fids 1 (a) and 2 (b), open RDWR.
fn pair(p: &mut Pipes) -> u64 {
    let q = p.attach(CTX, 0, b"new").unwrap();
    assert_eq!(p.walk(CTX, 0, 1, &["a"]).unwrap().nwqid, 1);
    assert_eq!(p.walk(CTX, 0, 2, &["b"]).unwrap().nwqid, 1);
    p.open(CTX, 1, ORDWR).unwrap();
    p.open(CTX, 2, ORDWR).unwrap();
    p.clunk(CTX, 0).unwrap();
    q.path >> 2
}

#[test]
fn both_ways_eof_broken() {
    let mut p = Pipes::new();
    let id = pair(&mut p);
    let mut buf = [0u8; 16];
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Err(MTOS_ERR_WOULD_BLOCK));
    assert_eq!(p.write(CTX, 1, 0, b"ping"), Ok(4));
    assert_eq!(p.write(CTX, 2, 0, b"pong"), Ok(4));
    assert_eq!(p.read(CTX, 2, 0, &mut buf[..2]), Ok(2));
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Ok(2));
    assert_eq!(&buf[..2], b"ng");
    assert_eq!(p.read(CTX, 1, 0, &mut buf), Ok(4));
    assert_eq!(&buf[..4], b"pong");

    // An unopened clone of a does not keep it open; closing it ends b's input.
    p.walk(CTX, 1, 3, &[]).unwrap();
    p.write(CTX, 1, 0, b"last").unwrap();
    p.clunk(CTX, 1).unwrap();
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Ok(4));
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Ok(0));
    assert_eq!(p.write(CTX, 2, 0, b"x"), Err(MTOS_ERR_BROKEN_PIPE));
    p.clunk(CTX, 3).unwrap();
    p.clunk(CTX, 2).unwrap();
    assert!(!p.pipes.contains_key(&id));
}

#[test]
fn full_and_shutdown() {
    let mut p = Pipes::new();
    pair(&mut p);
    let big = vec![7u8; CAP + 10];
    assert_eq!(p.write(CTX, 1, 0, &big), Ok(CAP));
    assert_eq!(p.write(CTX, 1, 0, b"x"), Err(MTOS_ERR_WOULD_BLOCK));
    let mut buf = vec![0u8; CAP];
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Ok(CAP));
    p.shutdown(CTX, 1, SHUT_WRITE).unwrap();
    assert_eq!(p.read(CTX, 2, 0, &mut buf), Ok(0));
    assert_eq!(p.write(CTX, 1, 0, b"x"), Err(MTOS_ERR_BROKEN_PIPE));
    assert_eq!(p.write(CTX, 2, 0, b"back"), Ok(4));
}

#[test]
fn clone_file_and_listing() {
    let mut p = Pipes::new();
    p.attach(CTX, 0, b"").unwrap();
    p.walk(CTX, 0, 1, &["new"]).unwrap();
    p.open(CTX, 1, 0).unwrap();
    let mut buf = [0u8; 512];
    let n = p.read(CTX, 1, 0, &mut buf).unwrap();
    let id = String::from(std::str::from_utf8(&buf[..n]).unwrap());
    assert_eq!(p.walk(CTX, 0, 2, &[&id, "b"]).unwrap().nwqid, 2);
    let n = p.read(CTX, 0, 0, &mut buf).unwrap();
    let (s, len) = Stat::decode(&buf[..n]).unwrap();
    assert_eq!((s.name(), Stat::decode(&buf[len..n]).unwrap().0.name()), ("new", id.as_str()));
    assert_eq!(p.walk(CTX, 0, 3, &["99"]).unwrap().nwqid, 0);
    assert_eq!(p.attach(CTX, 4, b"bogus"), Err(MTOS_ERR_INVALID_ARG));
}

fn frame(tag: u16, m: &Msg) -> Vec<u8> {
    let mut b = vec![0u8; 256];
    let n = encode(tag, m, &mut b).unwrap();
    b.truncate(n);
    b
}

#[test]
fn posted_end() {
    let mut p = Pipes::new();
    let id = pair(&mut p);
    assert_eq!(p.post(2), Ok(id));
    assert_eq!(p.post(2), Err(MTOS_ERR_BUSY));
    p.clunk(CTX, 2).unwrap();
    p.attach_post(id, ChannelId(999));

    // A request goes to the server end, a; its reply is routed, not kept.
    let t = frame(5, &Msg::Tclunk { fid: 1 });
    p.forward(id, 5, &t).unwrap();
    let mut buf = [0u8; 64];
    assert_eq!(p.read(CTX, 1, 0, &mut buf), Ok(t.len()));
    assert_eq!(&buf[..t.len()], &t[..]);
    let r = frame(5, &Msg::Rclunk);
    assert_eq!(p.write(CTX, 1, 0, &r[..3]), Ok(3));
    assert_eq!(p.write(CTX, 1, 0, &r[3..]), Ok(r.len() - 3));
    let pp = p.pipes.get(&id).unwrap();
    assert!(pp.buf[0].is_empty() && pp.post.as_ref().unwrap().inflight.is_empty());

    // The server going fails what is in flight, and what comes after.
    p.forward(id, 6, &frame(6, &Msg::Tclunk { fid: 2 })).unwrap();
    p.clunk(CTX, 1).unwrap();
    assert!(p.pipes.get(&id).unwrap().post.as_ref().unwrap().inflight.is_empty());
    assert_eq!(p.forward(id, 7, &t), Err(MTOS_ERR_BROKEN_PIPE));
    assert!(p.pipes.contains_key(&id));
}
