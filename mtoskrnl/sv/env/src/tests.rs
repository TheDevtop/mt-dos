// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

extern crate std;

use base_proto::{OWRITE, ORDWR};

use super::*;

fn ctx(c: u64) -> ReqCtx {
    ReqCtx { client: ClientId(c), tag: 0 }
}

fn get(e: &mut Env, c: u64, name: &str) -> Result<Vec<u8>, MtStatus> {
    e.attach(ctx(c), 90, b"")?;
    if e.walk(ctx(c), 90, 91, &[name])?.nwqid != 1 {
        return Err(MTOS_ERR_NOT_FOUND);
    }
    let mut buf = [0u8; 64];
    let n = e.read(ctx(c), 91, 0, &mut buf)?;
    e.clunk(ctx(c), 91)?;
    Ok(buf[..n].to_vec())
}

#[test]
fn per_client_and_fork() {
    let mut e = Env::new();
    e.attach(ctx(1), 0, b"").unwrap();
    let (q, _) = e.create(ctx(1), 0, "path", ORDWR, QID_FILE).unwrap();
    assert_eq!(q.kind, QID_FILE);
    assert_eq!(e.write(ctx(1), 0, 0, b"C:\\bin"), Ok(6));
    assert_eq!(get(&mut e, 1, "path").unwrap(), b"C:\\bin");
    assert_eq!(get(&mut e, 2, "path"), Err(MTOS_ERR_NOT_FOUND));

    e.fork(ClientId(1), ClientId(3));
    assert_eq!(get(&mut e, 3, "path").unwrap(), b"C:\\bin");
    e.attach(ctx(3), 5, b"").unwrap();
    e.walk(ctx(3), 5, 6, &["path"]).unwrap();
    e.open(ctx(3), 6, OWRITE | OTRUNC).unwrap();
    e.write(ctx(3), 6, 0, b"x").unwrap();
    assert_eq!(get(&mut e, 3, "path").unwrap(), b"x");
    assert_eq!(get(&mut e, 1, "path").unwrap(), b"C:\\bin");

    e.attach(ctx(1), 7, b"").unwrap();
    assert_eq!(e.create(ctx(1), 7, "path", 0, QID_FILE), Err(MTOS_ERR_EXISTS));
    assert_eq!(e.create(ctx(1), 7, "dir", 0, QID_DIR), Err(MTOS_ERR_UNSUPPORTED));
    e.sets.remove(&ClientId(3));
    assert_eq!(get(&mut e, 3, "path"), Err(MTOS_ERR_NOT_FOUND));
}

#[test]
fn append_wstat_remove_dir() {
    let mut e = Env::new();
    e.attach(ctx(1), 0, b"").unwrap();
    e.create(ctx(1), 0, "a", OWRITE | OAPPEND, QID_FILE).unwrap();
    e.write(ctx(1), 0, 0, b"12").unwrap();
    e.write(ctx(1), 0, 0, b"34").unwrap();
    assert_eq!(get(&mut e, 1, "a").unwrap(), b"1234");
    let mut st = Stat::unset();
    st.size = 1;
    e.wstat(ctx(1), 0, &st).unwrap();
    assert_eq!(get(&mut e, 1, "a").unwrap(), b"1");
    st.size = VAR_MAX as u64 + 1;
    assert_eq!(e.wstat(ctx(1), 0, &st), Err(MTOS_ERR_NO_MEM));

    e.attach(ctx(1), 1, b"").unwrap();
    let mut buf = [0u8; 256];
    let n = e.read(ctx(1), 1, 0, &mut buf).unwrap();
    let (s, _) = Stat::decode(&buf[..n]).unwrap();
    assert_eq!((s.name(), s.size), ("a", 1));
    assert_eq!(e.remove(ctx(1), 1), Err(MTOS_ERR_ACCESS));
    e.remove(ctx(1), 0).unwrap();
    assert_eq!(get(&mut e, 1, "a"), Err(MTOS_ERR_NOT_FOUND));
}
