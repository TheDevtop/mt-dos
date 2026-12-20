// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use base_proto::ClientId;

use super::*;

const CTX: ReqCtx = ReqCtx { client: ClientId(1), tag: 0 };

fn opened(name: &str) -> Dev {
    let mut d = Dev::new();
    d.attach(CTX, 0, b"").unwrap();
    assert_eq!(d.walk(CTX, 0, 1, &[name]).unwrap().nwqid, 1);
    d
}

#[test]
fn cooked_lines() {
    let mut d = opened("cons");
    let mut buf = [0u8; 64];
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Err(MTOS_ERR_WOULD_BLOCK));
    d.input(b"dir\x7f\x7fx\r");
    d.input(b"type a\n");
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Ok(3));
    assert_eq!(&buf[..3], b"dx\n");
    assert_eq!(d.read(CTX, 1, 0, &mut buf[..4]), Ok(4));
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Ok(3));
    assert_eq!(&buf[..3], b" a\n");
    // Backspace takes a whole UTF-8 character; ^D ends a partial line.
    d.input("é\x08ok\x04".as_bytes());
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Ok(2));
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Err(MTOS_ERR_WOULD_BLOCK));
    d.input(b"\x04");
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Ok(0));
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Err(MTOS_ERR_WOULD_BLOCK));
}

#[test]
fn null_zero_dir() {
    let mut d = opened("zero");
    let mut buf = [7u8; 8];
    assert_eq!(d.read(CTX, 1, 0, &mut buf), Ok(8));
    assert_eq!(buf, [0; 8]);
    assert_eq!(d.walk(CTX, 0, 2, &["null"]).unwrap().nwqid, 1);
    assert_eq!(d.read(CTX, 2, 0, &mut buf), Ok(0));
    assert_eq!(d.write(CTX, 2, 0, b"gone"), Ok(4));
    let mut big = [0u8; 512];
    let n = d.read(CTX, 0, 0, &mut big).unwrap();
    let (st, len) = Stat::decode(&big[..n]).unwrap();
    assert_eq!(st.name(), "cons");
    assert_eq!(Stat::decode(&big[len..n]).unwrap().0.name(), "null");
}
