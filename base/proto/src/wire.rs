// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::*;
use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_BUFFER_TOO_SMALL, MTOS_ERR_INVALID_ARG, MTOS_OK, MtStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub size: u32,
    pub msg_type: u8,
    pub tag: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg<'a> {
    Tversion { msize: u32, version: &'a str },
    Rversion { msize: u32, version: &'a str },
    Tattach { fid: u32, args: &'a [u8] },
    Rattach { qid: Qid },
    Rerror { status: MtStatus, diag: &'a str },
    Tflush { old_tag: u16 },
    Rflush,
    Twalk { fid: u32, new_fid: u32, nwname: u16, wname: [&'a str; MAXWELEM] },
    Rwalk(WalkResult),
    Topen { fid: u32, mode: u8 },
    Ropen { qid: Qid, iounit: u32 },
    Tcreate { fid: u32, name: &'a str, mode: u8, kind: u8 },
    Rcreate { qid: Qid, iounit: u32 },
    Tread { fid: u32, offset: u64, count: u32 },
    Rread { data: &'a [u8] },
    Twrite { fid: u32, offset: u64, data: &'a [u8] },
    Rwrite { count: u32 },
    Tclunk { fid: u32 },
    Rclunk,
    Tremove { fid: u32 },
    Rremove,
    Tstat { fid: u32 },
    Rstat(Stat),
    Twstat { fid: u32, stat: Stat },
    Rwstat,
    Tshutdown { fid: u32, how: u8 },
    Rshutdown,
    Tring { fid: u32, tx_bytes: u32, rx_bytes: u32 },
    Rring { section_id: u64, flags: u32 },
}

impl Msg<'_> {
    pub fn msg_type(&self) -> u8 {
        match self {
            Msg::Tversion { .. } => TVERSION,
            Msg::Rversion { .. } => RVERSION,
            Msg::Tattach { .. } => TATTACH,
            Msg::Rattach { .. } => RATTACH,
            Msg::Rerror { .. } => RERROR,
            Msg::Tflush { .. } => TFLUSH,
            Msg::Rflush => RFLUSH,
            Msg::Twalk { .. } => TWALK,
            Msg::Rwalk(_) => RWALK,
            Msg::Topen { .. } => TOPEN,
            Msg::Ropen { .. } => ROPEN,
            Msg::Tcreate { .. } => TCREATE,
            Msg::Rcreate { .. } => RCREATE,
            Msg::Tread { .. } => TREAD,
            Msg::Rread { .. } => RREAD,
            Msg::Twrite { .. } => TWRITE,
            Msg::Rwrite { .. } => RWRITE,
            Msg::Tclunk { .. } => TCLUNK,
            Msg::Rclunk => RCLUNK,
            Msg::Tremove { .. } => TREMOVE,
            Msg::Rremove => RREMOVE,
            Msg::Tstat { .. } => TSTAT,
            Msg::Rstat(_) => RSTAT,
            Msg::Twstat { .. } => TWSTAT,
            Msg::Rwstat => RWSTAT,
            Msg::Tshutdown { .. } => TSHUTDOWN,
            Msg::Rshutdown => RSHUTDOWN,
            Msg::Tring { .. } => TRING,
            Msg::Rring { .. } => RRING,
        }
    }
}

pub fn twalk<'a>(fid: u32, new_fid: u32, names: &[&'a str]) -> Result<Msg<'a>, MtStatus> {
    if names.len() > MAXWELEM {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let mut wname = [""; MAXWELEM];
    wname[..names.len()].copy_from_slice(names);
    Ok(Msg::Twalk { fid, new_fid, nwname: names.len() as u16, wname })
}

/// A walk element: a single pre-split path segment, as Tcreate's name.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', '/'])
}

fn valid_open(mode: u8) -> bool {
    mode & !(3 | OTRUNC | OAPPEND) == 0 && mode & 3 != 3
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], MtStatus> {
        let end = self.pos.checked_add(n).ok_or(MTOS_ERR_BAD_FORMAT)?;
        let b = self.buf.get(self.pos..end).ok_or(MTOS_ERR_BAD_FORMAT)?;
        self.pos = end;
        Ok(b)
    }

    fn u8(&mut self) -> Result<u8, MtStatus> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, MtStatus> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, MtStatus> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, MtStatus> {
        let b = self.take(8)?;
        let mut a = [0; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    fn bytes(&mut self) -> Result<&'a [u8], MtStatus> {
        let n = self.u16()?;
        self.take(n as usize)
    }

    fn bytes4(&mut self) -> Result<&'a [u8], MtStatus> {
        let n = self.u32()?;
        self.take(n as usize)
    }

    fn str(&mut self) -> Result<&'a str, MtStatus> {
        let s = core::str::from_utf8(self.bytes()?).map_err(|_| MTOS_ERR_BAD_FORMAT)?;
        if s.contains('\0') {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        Ok(s)
    }

    fn qid(&mut self) -> Result<Qid, MtStatus> {
        Ok(Qid { kind: self.u8()?, version: self.u32()?, path: self.u64()? })
    }

    fn stat(&mut self) -> Result<Stat, MtStatus> {
        let (st, n) = Stat::decode(&self.buf[self.pos..])?;
        self.pos += n;
        Ok(st)
    }
}

struct Writer<'a> {
    out: &'a mut [u8],
    pos: usize,
}

impl Writer<'_> {
    fn put(&mut self, b: &[u8]) -> Result<(), MtStatus> {
        let end = self.pos.checked_add(b.len()).ok_or(MTOS_ERR_BUFFER_TOO_SMALL)?;
        let dst = self.out.get_mut(self.pos..end).ok_or(MTOS_ERR_BUFFER_TOO_SMALL)?;
        dst.copy_from_slice(b);
        self.pos = end;
        Ok(())
    }

    fn u8(&mut self, v: u8) -> Result<(), MtStatus> {
        self.put(&[v])
    }

    fn u16(&mut self, v: u16) -> Result<(), MtStatus> {
        self.put(&v.to_le_bytes())
    }

    fn u32(&mut self, v: u32) -> Result<(), MtStatus> {
        self.put(&v.to_le_bytes())
    }

    fn u64(&mut self, v: u64) -> Result<(), MtStatus> {
        self.put(&v.to_le_bytes())
    }

    fn bytes(&mut self, b: &[u8]) -> Result<(), MtStatus> {
        let n = u16::try_from(b.len()).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        self.u16(n)?;
        self.put(b)
    }

    fn bytes4(&mut self, b: &[u8]) -> Result<(), MtStatus> {
        let n = u32::try_from(b.len()).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        self.u32(n)?;
        self.put(b)
    }

    fn str(&mut self, s: &str) -> Result<(), MtStatus> {
        if s.contains('\0') {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        self.bytes(s.as_bytes())
    }

    fn qid(&mut self, q: &Qid) -> Result<(), MtStatus> {
        self.u8(q.kind)?;
        self.u32(q.version)?;
        self.u64(q.path)
    }

    fn stat(&mut self, st: &Stat) -> Result<(), MtStatus> {
        let n = st.encode(&mut self.out[self.pos..])?;
        self.pos += n;
        Ok(())
    }
}

impl Stat {
    /// Decodes one length-prefixed record and returns it with the bytes consumed.
    pub fn decode(buf: &[u8]) -> Result<(Stat, usize), MtStatus> {
        let mut r = Reader { buf, pos: 0 };
        let len = r.u16()? as usize;
        if len < STAT_MIN_LEN || len > buf.len() {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        r.buf = &buf[..len];
        let qid = r.qid()?;
        let mut st = Stat::new(qid, r.u32()?, r.u64()?, r.u64()?);
        let name = r.str()?;
        if name.len() > STAT_NAME_MAX {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        st.set_name(name)?;
        // Unknown trailing bytes up to len are for forward compatibility.
        Ok((st, len))
    }

    pub fn encode(&self, out: &mut [u8]) -> Result<usize, MtStatus> {
        let n = self.wire_len();
        let mut w = Writer { out, pos: 0 };
        w.u16(n as u16)?;
        w.qid(&self.qid)?;
        w.u32(self.mode)?;
        w.u64(self.size)?;
        w.u64(self.mtime_ns)?;
        w.str(self.name())?;
        Ok(n)
    }
}

/// A directory read: the records of stats from offset, which must be 0 or
/// a record boundary, as many whole ones as fit in out. Past the end is EOF.
pub fn dir_read(stats: &[Stat], offset: u64, out: &mut [u8]) -> Result<usize, MtStatus> {
    let mut pos = 0u64;
    let mut n = 0;
    for s in stats {
        let len = s.wire_len();
        if pos < offset {
            pos += len as u64;
            continue;
        }
        if pos > offset {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if len > out.len() - n {
            return if n == 0 { Err(MTOS_ERR_BUFFER_TOO_SMALL) } else { Ok(n) };
        }
        n += s.encode(&mut out[n..])?;
    }
    if n == 0 && pos > offset {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    Ok(n)
}

/// Decodes the first message in buf. Bytes past the header's size are left
/// for the caller.
pub fn decode(buf: &[u8], msize: u32) -> Result<(Header, Msg<'_>), MtStatus> {
    if buf.len() < HEADER_LEN {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let h = Header { size, msg_type: buf[4], tag: u16::from_le_bytes([buf[5], buf[6]]) };
    let n = size as usize;
    if n < HEADER_LEN || n > buf.len() || size > msize.min(MAX_MSIZE) {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    if (h.msg_type == TVERSION || h.msg_type == RVERSION) && h.tag != NO_TAG {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let mut r = Reader { buf: &buf[HEADER_LEN..n], pos: 0 };
    let m = match h.msg_type {
        TVERSION => Msg::Tversion { msize: r.u32()?, version: r.str()? },
        RVERSION => Msg::Rversion { msize: r.u32()?, version: r.str()? },
        TATTACH => Msg::Tattach { fid: r.u32()?, args: r.bytes()? },
        RATTACH => Msg::Rattach { qid: r.qid()? },
        RERROR => {
            let status = r.u32()?;
            if status == MTOS_OK {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            Msg::Rerror { status, diag: r.str()? }
        }
        TFLUSH => Msg::Tflush { old_tag: r.u16()? },
        RFLUSH => Msg::Rflush,
        TWALK => {
            let fid = r.u32()?;
            let new_fid = r.u32()?;
            let nwname = r.u16()?;
            if nwname as usize > MAXWELEM {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            let mut wname = [""; MAXWELEM];
            for w in wname.iter_mut().take(nwname as usize) {
                *w = r.str()?;
                if !valid_name(w) {
                    return Err(MTOS_ERR_BAD_FORMAT);
                }
            }
            Msg::Twalk { fid, new_fid, nwname, wname }
        }
        RWALK => {
            let mut wr = WalkResult { nwqid: r.u16()?, ..WalkResult::default() };
            if wr.nwqid as usize > MAXWELEM {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            for q in wr.wqid.iter_mut().take(wr.nwqid as usize) {
                *q = r.qid()?;
            }
            Msg::Rwalk(wr)
        }
        TOPEN => {
            let fid = r.u32()?;
            let mode = r.u8()?;
            if !valid_open(mode) {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            Msg::Topen { fid, mode }
        }
        ROPEN => Msg::Ropen { qid: r.qid()?, iounit: r.u32()? },
        TCREATE => {
            let fid = r.u32()?;
            let name = r.str()?;
            let mode = r.u8()?;
            let kind = r.u8()?;
            if !valid_name(name) || !valid_open(mode) || (kind != QID_FILE && kind != QID_DIR) {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            Msg::Tcreate { fid, name, mode, kind }
        }
        RCREATE => Msg::Rcreate { qid: r.qid()?, iounit: r.u32()? },
        TREAD => Msg::Tread { fid: r.u32()?, offset: r.u64()?, count: r.u32()? },
        RREAD => Msg::Rread { data: r.bytes4()? },
        TWRITE => Msg::Twrite { fid: r.u32()?, offset: r.u64()?, data: r.bytes4()? },
        RWRITE => Msg::Rwrite { count: r.u32()? },
        TCLUNK => Msg::Tclunk { fid: r.u32()? },
        RCLUNK => Msg::Rclunk,
        TREMOVE => Msg::Tremove { fid: r.u32()? },
        RREMOVE => Msg::Rremove,
        TSTAT => Msg::Tstat { fid: r.u32()? },
        RSTAT => Msg::Rstat(r.stat()?),
        TWSTAT => Msg::Twstat { fid: r.u32()?, stat: r.stat()? },
        RWSTAT => Msg::Rwstat,
        TSHUTDOWN => {
            let fid = r.u32()?;
            let how = r.u8()?;
            if !(SHUT_READ..=SHUT_BOTH).contains(&how) {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            Msg::Tshutdown { fid, how }
        }
        RSHUTDOWN => Msg::Rshutdown,
        TRING => Msg::Tring { fid: r.u32()?, tx_bytes: r.u32()?, rx_bytes: r.u32()? },
        RRING => Msg::Rring { section_id: r.u64()?, flags: r.u32()? },
        _ => return Err(MTOS_ERR_BAD_FORMAT),
    };
    if r.pos != r.buf.len() {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    Ok((h, m))
}

/// Encodes m into out and returns the message size.
pub fn encode(tag: u16, m: &Msg, out: &mut [u8]) -> Result<usize, MtStatus> {
    let mut w = Writer { out, pos: HEADER_LEN };
    if w.out.len() < HEADER_LEN {
        return Err(MTOS_ERR_BUFFER_TOO_SMALL);
    }
    match m {
        Msg::Tversion { msize, version } | Msg::Rversion { msize, version } => {
            w.u32(*msize)?;
            w.str(version)?;
        }
        Msg::Tattach { fid, args } => {
            w.u32(*fid)?;
            w.bytes(args)?;
        }
        Msg::Rattach { qid } => w.qid(qid)?,
        Msg::Rerror { status, diag } => {
            w.u32(*status)?;
            w.str(diag)?;
        }
        Msg::Tflush { old_tag } => w.u16(*old_tag)?,
        Msg::Twalk { fid, new_fid, nwname, wname } => {
            let n = *nwname as usize;
            if n > MAXWELEM {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            w.u32(*fid)?;
            w.u32(*new_fid)?;
            w.u16(*nwname)?;
            for s in &wname[..n] {
                w.str(s)?;
            }
        }
        Msg::Rwalk(wr) => {
            if wr.nwqid as usize > MAXWELEM {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            w.u16(wr.nwqid)?;
            for q in wr.qids() {
                w.qid(q)?;
            }
        }
        Msg::Topen { fid, mode } => {
            w.u32(*fid)?;
            w.u8(*mode)?;
        }
        Msg::Ropen { qid, iounit } | Msg::Rcreate { qid, iounit } => {
            w.qid(qid)?;
            w.u32(*iounit)?;
        }
        Msg::Tcreate { fid, name, mode, kind } => {
            w.u32(*fid)?;
            w.str(name)?;
            w.u8(*mode)?;
            w.u8(*kind)?;
        }
        Msg::Tread { fid, offset, count } => {
            w.u32(*fid)?;
            w.u64(*offset)?;
            w.u32(*count)?;
        }
        Msg::Rread { data } => w.bytes4(data)?,
        Msg::Twrite { fid, offset, data } => {
            w.u32(*fid)?;
            w.u64(*offset)?;
            w.bytes4(data)?;
        }
        Msg::Rwrite { count } => w.u32(*count)?,
        Msg::Tclunk { fid } | Msg::Tremove { fid } | Msg::Tstat { fid } => w.u32(*fid)?,
        Msg::Rstat(st) => w.stat(st)?,
        Msg::Twstat { fid, stat } => {
            w.u32(*fid)?;
            w.stat(stat)?;
        }
        Msg::Tshutdown { fid, how } => {
            w.u32(*fid)?;
            w.u8(*how)?;
        }
        Msg::Tring { fid, tx_bytes, rx_bytes } => {
            w.u32(*fid)?;
            w.u32(*tx_bytes)?;
            w.u32(*rx_bytes)?;
        }
        Msg::Rring { section_id, flags } => {
            w.u64(*section_id)?;
            w.u32(*flags)?;
        }
        Msg::Rflush | Msg::Rclunk | Msg::Rremove | Msg::Rwstat | Msg::Rshutdown => {}
    }
    let n = w.pos;
    if n > MAX_MSIZE as usize {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    w.out[0..4].copy_from_slice(&(n as u32).to_le_bytes());
    w.out[4] = m.msg_type();
    w.out[5..7].copy_from_slice(&tag.to_le_bytes());
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat() -> Stat {
        let mut st = Stat::new(Qid { kind: QID_DIR, version: 3, path: 0x1122 }, STAT_READ, 4096, 77);
        st.set_name("README.TXT").unwrap();
        st
    }

    fn roundtrip(tag: u16, m: Msg) {
        let mut buf = [0u8; 1024];
        let n = encode(tag, &m, &mut buf).unwrap();
        let (h, d) = decode(&buf[..n], DEFAULT_MSIZE).unwrap();
        assert_eq!(h, Header { size: n as u32, msg_type: m.msg_type(), tag });
        assert_eq!(d, m);
    }

    #[test]
    fn roundtrip_all() {
        let q = Qid { kind: QID_FILE, version: 1, path: 42 };
        let mut wr = WalkResult { nwqid: 2, ..WalkResult::default() };
        wr.wqid[0] = q;
        wr.wqid[1] = Qid { kind: QID_DIR, version: 0, path: 7 };
        let msgs = [
            Msg::Rattach { qid: q },
            Msg::Tattach { fid: 1, args: b"part=1" },
            Msg::Rerror { status: base_abi::MTOS_ERR_NOT_FOUND, diag: "no such file" },
            Msg::Tflush { old_tag: 9 },
            Msg::Rflush,
            twalk(1, 2, &["sys", "cmd.exe"]).unwrap(),
            twalk(1, 2, &[]).unwrap(),
            Msg::Rwalk(wr),
            Msg::Topen { fid: 1, mode: ORDWR | OAPPEND },
            Msg::Ropen { qid: q, iounit: 0 },
            Msg::Tcreate { fid: 1, name: "new.txt", mode: OWRITE, kind: QID_FILE },
            Msg::Rcreate { qid: q, iounit: 8192 },
            Msg::Tread { fid: 1, offset: 1 << 40, count: 512 },
            Msg::Rread { data: b"hello" },
            Msg::Rread { data: b"" },
            Msg::Twrite { fid: 1, offset: 3, data: b"abc" },
            Msg::Rwrite { count: 3 },
            Msg::Tclunk { fid: 5 },
            Msg::Rclunk,
            Msg::Tremove { fid: 5 },
            Msg::Rremove,
            Msg::Tstat { fid: 5 },
            Msg::Rstat(stat()),
            Msg::Twstat { fid: 5, stat: Stat::unset() },
            Msg::Rwstat,
            Msg::Tshutdown { fid: 5, how: SHUT_WRITE },
            Msg::Rshutdown,
            Msg::Tring { fid: 5, tx_bytes: 65536, rx_bytes: 65536 },
            Msg::Rring { section_id: 0xdead_beef, flags: 0 },
        ];
        for m in msgs {
            roundtrip(7, m);
        }
        roundtrip(NO_TAG, Msg::Tversion { msize: DEFAULT_MSIZE, version: PROTO_VERSION });
        roundtrip(NO_TAG, Msg::Rversion { msize: 8192, version: PROTO_VERSION });
    }

    #[test]
    fn stat_roundtrip_and_trailing() {
        let st = stat();
        let mut buf = [0u8; 128];
        let n = st.encode(&mut buf).unwrap();
        assert_eq!(n, STAT_MIN_LEN + 10);
        assert_eq!(Stat::decode(&buf[..n]).unwrap(), (st, n));

        // Grow len to cover unknown trailing bytes: they are skipped.
        buf[0..2].copy_from_slice(&((n + 3) as u16).to_le_bytes());
        assert_eq!(Stat::decode(&buf[..n + 3]).unwrap(), (st, n + 3));
    }

    #[test]
    fn stat_malformed() {
        let mut buf = [0u8; 128];
        let n = stat().encode(&mut buf).unwrap();
        assert_eq!(Stat::decode(&buf[..n - 1]), Err(MTOS_ERR_BAD_FORMAT));
        let mut b = buf;
        b[0..2].copy_from_slice(&36u16.to_le_bytes());
        assert_eq!(Stat::decode(&b[..n]), Err(MTOS_ERR_BAD_FORMAT));
        // name runs past len
        let mut b = buf;
        b[35..37].copy_from_slice(&11u16.to_le_bytes());
        assert_eq!(Stat::decode(&b[..n]), Err(MTOS_ERR_BAD_FORMAT));
        // NUL in name
        let mut b = buf;
        b[37] = 0;
        assert_eq!(Stat::decode(&b[..n]), Err(MTOS_ERR_BAD_FORMAT));
        assert_eq!(Stat::decode(&[]), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn stat_name_limits() {
        let mut st = Stat::unset();
        let long = [b'a'; STAT_NAME_MAX + 1];
        let long = core::str::from_utf8(&long).unwrap();
        assert_eq!(st.set_name(long), Err(MTOS_ERR_INVALID_ARG));
        assert_eq!(st.set_name(&long[..STAT_NAME_MAX]), Ok(()));
        assert_eq!(st.set_name("a\0b"), Err(MTOS_ERR_INVALID_ARG));
    }

    fn enc(tag: u16, m: Msg) -> ([u8; 256], usize) {
        let mut buf = [0u8; 256];
        let n = encode(tag, &m, &mut buf).unwrap();
        (buf, n)
    }

    #[test]
    fn header_bounds() {
        let (mut b, n) = enc(1, Msg::Tclunk { fid: 1 });
        assert_eq!(decode(&b[..6], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        assert_eq!(decode(&b[..n - 1], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        assert_eq!(decode(&b[..n], n as u32 - 1), Err(MTOS_ERR_BAD_FORMAT));
        // Bytes past size belong to the next message.
        assert!(decode(&b[..n + 4], DEFAULT_MSIZE).is_ok());
        b[0..4].copy_from_slice(&6u32.to_le_bytes());
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        // Trailing unconsumed payload.
        b[0..4].copy_from_slice(&((n + 1) as u32).to_le_bytes());
        assert_eq!(decode(&b[..n + 1], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        // Unknown and reserved message types.
        let (mut b, n) = enc(1, Msg::Tclunk { fid: 1 });
        b[4] = 102;
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn msize_capped() {
        let data = [0u8; 16];
        let mut buf = [0u8; 64];
        let n = encode(1, &Msg::Rread { data: &data }, &mut buf).unwrap();
        assert!(decode(&buf[..n], u32::MAX).is_ok());
        assert_eq!(decode(&buf[..n], 20), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn version_needs_notag() {
        let (b, n) = enc(3, Msg::Tversion { msize: 1, version: PROTO_VERSION });
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn bad_strings() {
        let (mut b, n) = enc(1, Msg::Rerror { status: 2, diag: "ab" });
        b[n - 1] = 0xff;
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        b[n - 1] = 0;
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        let mut buf = [0u8; 32];
        let m = Msg::Rerror { status: 2, diag: "a\0" };
        assert_eq!(encode(1, &m, &mut buf), Err(MTOS_ERR_INVALID_ARG));
        let (b, n) = enc(1, Msg::Rerror { status: MTOS_OK, diag: "" });
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn walk_rules() {
        for bad in ["", ".", "..", "a\\b", "a/b"] {
            let (b, n) = enc(1, twalk(1, 2, &["ok", bad]).unwrap());
            assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT), "{bad:?}");
        }
        let names = ["x"; MAXWELEM + 1];
        assert_eq!(twalk(1, 2, &names), Err(MTOS_ERR_INVALID_ARG));
        let (mut b, n) = enc(1, twalk(1, 2, &[]).unwrap());
        b[15..17].copy_from_slice(&(MAXWELEM as u16 + 1).to_le_bytes());
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        let (mut b, n) = enc(1, Msg::Rwalk(WalkResult::default()));
        b[7..9].copy_from_slice(&(MAXWELEM as u16 + 1).to_le_bytes());
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn open_create_shutdown_rules() {
        for mode in [3, 0x04, 0x80, ORDWR | 0x40] {
            let (b, n) = enc(1, Msg::Topen { fid: 1, mode });
            assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT), "{mode:#x}");
        }
        for kind in [QID_RING, QID_APPEND, QID_DIR | QID_EXCL] {
            let (b, n) = enc(1, Msg::Tcreate { fid: 1, name: "x", mode: 0, kind });
            assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT), "{kind:#x}");
        }
        let (b, n) = enc(1, Msg::Tcreate { fid: 1, name: "..", mode: 0, kind: QID_FILE });
        assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        for how in [0, 4] {
            let (b, n) = enc(1, Msg::Tshutdown { fid: 1, how });
            assert_eq!(decode(&b[..n], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT));
        }
    }

    #[test]
    fn truncated_payloads() {
        let (b, n) = enc(1, Msg::Twrite { fid: 1, offset: 0, data: b"abcdef" });
        for cut in HEADER_LEN..n {
            let mut t = [0u8; 256];
            t[..cut].copy_from_slice(&b[..cut]);
            t[0..4].copy_from_slice(&(cut as u32).to_le_bytes());
            assert_eq!(decode(&t[..cut], DEFAULT_MSIZE), Err(MTOS_ERR_BAD_FORMAT), "{cut}");
        }
    }

    #[test]
    fn dir_reads() {
        let mut a = stat();
        a.set_name("a").unwrap();
        let v = [a, stat(), a];
        let (la, lb) = (a.wire_len(), stat().wire_len());
        let mut buf = [0u8; 512];
        assert_eq!(dir_read(&v, 0, &mut buf), Ok(2 * la + lb));
        assert_eq!(Stat::decode(&buf[la..]).unwrap().0, stat());
        assert_eq!(dir_read(&v, 0, &mut buf[..la + lb - 1]), Ok(la));
        assert_eq!(dir_read(&v, la as u64, &mut buf), Ok(la + lb));
        assert_eq!(dir_read(&v, 1, &mut buf), Err(MTOS_ERR_INVALID_ARG));
        assert_eq!(dir_read(&v, (la + lb + 1) as u64, &mut buf), Err(MTOS_ERR_INVALID_ARG));
        assert_eq!(dir_read(&v, (2 * la + lb) as u64, &mut buf), Ok(0));
        assert_eq!(dir_read(&v, 999, &mut buf), Ok(0));
        assert_eq!(dir_read(&v, 0, &mut buf[..la - 1]), Err(MTOS_ERR_BUFFER_TOO_SMALL));
    }

    #[test]
    fn encode_too_small() {
        let mut buf = [0u8; 10];
        let m = Msg::Twrite { fid: 1, offset: 0, data: b"abcdef" };
        assert_eq!(encode(1, &m, &mut buf), Err(MTOS_ERR_BUFFER_TOO_SMALL));
        assert_eq!(encode(1, &Msg::Rflush, &mut buf[..6]), Err(MTOS_ERR_BUFFER_TOO_SMALL));
        let mut buf = [0u8; 40];
        assert_eq!(encode(1, &Msg::Rstat(stat()), &mut buf), Err(MTOS_ERR_BUFFER_TOO_SMALL));
    }
}
