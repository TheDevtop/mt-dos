// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use base_proto::ClientId;

use super::*;

const CTX: ReqCtx = ReqCtx { client: ClientId(1), tag: 0 };

#[test]
fn publish_walk_remove() {
    let mut s = Srv::new();
    s.publish("blk0", ChannelId(7)).unwrap();
    assert_eq!(s.publish("blk0", ChannelId(8)), Err(MTOS_ERR_EXISTS));
    for bad in ["", "..", "a\\b", "a/b"] {
        assert_eq!(s.publish(bad, ChannelId(8)), Err(MTOS_ERR_INVALID_ARG));
    }
    s.attach(CTX, 0, b"").unwrap();
    assert_eq!(s.channel(0), Err(MTOS_ERR_IS_DIR));
    assert_eq!(s.walk(CTX, 0, 1, &["nope"]).unwrap().nwqid, 0);
    assert_eq!(s.walk(CTX, 0, 1, &["blk0", "x"]).unwrap().nwqid, 1);
    assert_eq!(s.walk(CTX, 0, 1, &["blk0"]).unwrap().nwqid, 1);
    assert_eq!(s.channel(1), Ok(ChannelId(7)));

    let mut buf = [0u8; 256];
    let n = s.read(CTX, 0, 0, &mut buf).unwrap();
    let (st, len) = Stat::decode(&buf[..n]).unwrap();
    assert_eq!((st.name(), len), ("blk0", n));

    s.remove(CTX, 1).unwrap();
    assert_eq!(s.read(CTX, 0, 0, &mut buf), Ok(0));
    assert_eq!(s.channel(1), Err(MTOS_ERR_NOT_FOUND));
}
