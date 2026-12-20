// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use alloc::vec;

use base_proto::ClientId;
use mtoskrnl_hal_core::DtIrq;

use super::*;

const CTX: ReqCtx = ReqCtx { client: ClientId(1), tag: 0 };

fn dev(path: &str) -> DtDevice {
    DtDevice {
        path: path.into(),
        compatible: vec!["arm,pl011".into(), "arm,primecell".into()],
        reg: vec![(0x900_0000, 0x1000)],
        interrupts: vec![DtIrq { intid: 33, flags: 4 }, DtIrq { intid: 27, flags: 0x3 }],
    }
}

fn read(d: &mut Dt, path: &[&str]) -> Result<Vec<u8>, MtStatus> {
    d.attach(CTX, 0, b"")?;
    if d.walk(CTX, 0, 1, path)?.nwqid as usize != path.len() {
        return Err(MTOS_ERR_NOT_FOUND);
    }
    let mut buf = [0u8; 512];
    let n = d.read(CTX, 1, 0, &mut buf)?;
    d.clunk(CTX, 1)?;
    Ok(buf[..n].to_vec())
}

fn names(b: &[u8]) -> Vec<String> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < b.len() {
        let (s, n) = Stat::decode(&b[at..]).unwrap();
        v.push(String::from(s.name()));
        at += n;
    }
    v
}

#[test]
fn serves_devices() {
    let mut d = Dt::new();
    // The root and a repeated name are left out.
    d.set(&[dev("/"), dev("/soc/serial@7e201000"), dev("/soc/serial@7e201000"), dev("/pl011@9000000")]);
    assert_eq!(names(&read(&mut d, &[]).unwrap()), ["soc.serial@7e201000", "pl011@9000000"]);
    assert_eq!(names(&read(&mut d, &["pl011@9000000"]).unwrap()), FILES);
    assert_eq!(read(&mut d, &["pl011@9000000", "compatible"]).unwrap(), b"arm,pl011\narm,primecell\n");
    assert_eq!(read(&mut d, &["pl011@9000000", "reg"]).unwrap(), b"0x9000000 0x1000\n");
    assert_eq!(read(&mut d, &["pl011@9000000", "interrupts"]).unwrap(), b"33 level-high\n27 0x3\n");
    assert_eq!(read(&mut d, &["pl011@9000000", "reg", "x"]), Err(MTOS_ERR_NOT_FOUND));
    assert_eq!(read(&mut d, &["nope"]), Err(MTOS_ERR_NOT_FOUND));

    d.attach(CTX, 0, b"").unwrap();
    d.walk(CTX, 0, 1, &["soc.serial@7e201000", "reg"]).unwrap();
    let mut s = Stat::new(qid(0), 0, 0, 0);
    d.stat(CTX, 1, &mut s).unwrap();
    assert_eq!((s.name(), s.size), ("reg", 17));
    assert_eq!(d.write(CTX, 1, 0, b"x"), Err(MTOS_ERR_ACCESS));
}
