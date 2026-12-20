// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use base_abi::MTOS_BIND_REPLACE;
use base_proto::ClientId;
use mtoskrnl_ns::Namespace;

use super::*;

#[test]
fn lists_the_clients_drives() {
    let chan = mtoskrnl_msg::open_channel(Arc::new(Vol::new())).unwrap();
    let mut n = Namespace::new(ClientId(70));
    n.mount(chan, "\\vol", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(chan, "d:\\", MTOS_BIND_REPLACE, b"").unwrap();
    n.mount(chan, "C:\\", MTOS_BIND_REPLACE, b"").unwrap();

    let (f, _) = n.walk("\\vol").unwrap();
    n.open(f, 0).unwrap();
    let b = n.read(f, 0, 512).unwrap();
    let (c, len) = Stat::decode(&b).unwrap();
    let (d, _) = Stat::decode(&b[len..]).unwrap();
    assert_eq!((c.name(), d.name()), ("C", "D"));
    assert!(n.walk("\\vol\\c").is_ok());
    assert_eq!(n.walk("\\vol\\E"), Err(MTOS_ERR_NOT_FOUND));

    // Another client sees its own table, here none.
    let mut other = Namespace::new(ClientId(71));
    other.mount(chan, "\\vol", MTOS_BIND_REPLACE, b"").unwrap();
    let (g, _) = other.walk("\\vol").unwrap();
    other.open(g, 0).unwrap();
    assert!(other.read(g, 0, 512).unwrap().is_empty());
}
