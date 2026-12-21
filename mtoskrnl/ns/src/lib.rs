// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Namespaces (19A): a shareable MountTable and per-process I/O state,
//! path resolution, union directories, binds and mounts.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod path;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::{
    MTOS_BIND_AFTER, MTOS_BIND_BEFORE, MTOS_BIND_CREATE, MTOS_BIND_REPLACE, MTOS_ERR_ACCESS, MTOS_ERR_BAD_FORMAT,
    MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_DIR, MTOS_ERR_NOT_FOUND, MTOS_NS_CLEAN, MTOS_NS_COPY, MTOS_NS_SHARE,
    MtStatus,
};
use base_proto::{ClientId, MAXWELEM, QID_DIR, Qid, STAT_NAME_MAX, Stat};
use mtoskrnl_ke_ts::Mutex;
use mtoskrnl_msg::{self as msg, ChannelId, KERNEL};

pub use path::{Path, fold, parse};

pub const SEP: char = '\\';

// \srv\, which every clean namespace starts with, as Plan 9's #s stays
// reachable after a clean rfork: 0 until mtoskrnl-ex sets it.
static SRV: AtomicU64 = AtomicU64::new(0);

/// The channel MTOS_NS_CLEAN namespaces have mounted at \srv.
pub fn set_srv(c: ChannelId) {
    SRV.store(c.0, Ordering::Release);
}
pub const FID_MAX: usize = 4096;

pub type MtFid = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RootPrefix {
    /// The virtual OS tree rooted at `\`.
    System,
    /// A drive root, ASCII uppercase b'A'..=b'Z'.
    Drive(u8),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountKey {
    pub root: RootPrefix,
    /// ASCII-lowercased, used only to match mount prefixes (2A).
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdPath {
    pub root: RootPrefix,
    /// Original case, for case-sensitive servers below the mount point.
    pub segments: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MountTarget {
    pub server: ChannelId,
    /// Owned by the table (client KERNEL), cloned on MTOS_NS_COPY.
    pub root_fid: u32,
    pub root_qid: Qid,
    pub attach_args: Vec<u8>,
    /// MTOS_BIND_CREATE: MtCreate in a union lands here (MCREATE).
    pub creatable: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MountTable {
    pub mounts: BTreeMap<MountKey, Vec<MountTarget>>,
}

#[derive(Debug, Clone)]
pub struct Fid {
    pub chan: ChannelId,
    pub sfid: u32,
    pub qid: Qid,
    pub iounit: u32,
    pub open: bool,
    /// The Topen/Tcreate mode, once open.
    pub mode: u8,
    // The path ended in `\`: opening a non-directory fails.
    expect_dir: bool,
    // Set when the fid is a union mount point: MtCreate picks a target.
    union: Option<MountKey>,
}

/// A process's fids, numbered from 0, lowest free first.
#[derive(Debug, Default)]
pub struct FidTable {
    fids: BTreeMap<MtFid, Fid>,
}

impl FidTable {
    pub fn get(&self, fid: MtFid) -> Result<&Fid, MtStatus> {
        self.fids.get(&fid).ok_or(MTOS_ERR_INVALID_ARG)
    }

    fn get_mut(&mut self, fid: MtFid) -> Result<&mut Fid, MtStatus> {
        self.fids.get_mut(&fid).ok_or(MTOS_ERR_INVALID_ARG)
    }

    fn remove(&mut self, fid: MtFid) -> Result<Fid, MtStatus> {
        self.fids.remove(&fid).ok_or(MTOS_ERR_INVALID_ARG)
    }

    fn insert(&mut self, f: Fid) -> Result<MtFid, MtStatus> {
        if self.fids.len() >= FID_MAX {
            return Err(MTOS_ERR_NO_MEM);
        }
        let mut n = 0;
        for &k in self.fids.keys() {
            if k != n {
                break;
            }
            n += 1;
        }
        self.fids.insert(n, f);
        Ok(n)
    }

    pub fn len(&self) -> usize {
        self.fids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fids.is_empty()
    }
}

/// Strictly per process, even under MTOS_NS_SHARE.
#[derive(Debug)]
pub struct ProcessIoState {
    pub cwd: CwdPath,
    /// Original-case current directory of each drive.
    pub drive_cwds: [Option<Vec<String>>; 26],
    pub fids: FidTable,
}

impl ProcessIoState {
    pub fn new() -> ProcessIoState {
        ProcessIoState {
            cwd: CwdPath { root: RootPrefix::System, segments: Vec::new() },
            drive_cwds: [const { None }; 26],
            fids: FidTable::default(),
        }
    }
}

impl Default for ProcessIoState {
    fn default() -> ProcessIoState {
        ProcessIoState::new()
    }
}

/// One process's view: its (maybe shared) mount table and its own I/O
/// state. Requests go out as client.
pub struct Namespace {
    pub client: ClientId,
    pub mounts: Arc<Mutex<MountTable>>,
    pub io: ProcessIoState,
}

// Rank 12 (mtoskrnl-design.md §4.1): under the process lock (10), above
// built-in servers (15) and msg (20). Never held across a message.
fn new_table(t: MountTable) -> Arc<Mutex<MountTable>> {
    Arc::new(Mutex::new(12, t))
}

// Each client's mount table, for servers such as \vol\ that answer per
// client. Rank 46: a leaf, released before any table is locked.
static TABLES: Mutex<BTreeMap<ClientId, Weak<Mutex<MountTable>>>> = Mutex::new(46, BTreeMap::new());

fn register(client: ClientId, t: &Arc<Mutex<MountTable>>) {
    let mut m = TABLES.lock();
    m.retain(|_, w| w.strong_count() > 0);
    m.insert(client, Arc::downgrade(t));
}

/// The drive letters client has mounted, in order.
pub fn drives(client: ClientId) -> Vec<u8> {
    let Some(t) = TABLES.lock().get(&client).and_then(Weak::upgrade) else {
        return Vec::new();
    };
    let mut v: Vec<u8> = t
        .lock()
        .mounts
        .keys()
        .filter_map(|k| match k.root {
            RootPrefix::Drive(d) => Some(d),
            RootPrefix::System => None,
        })
        .collect();
    v.dedup();
    v
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && s.len() <= STAT_NAME_MAX && !s.contains(['\\', '/', '\0'])
}

/// Walks rest from t's root into a new fid owned by client, MAXWELEM names
/// per Twalk.
fn walk_from(client: ClientId, t: &MountTarget, rest: &[&str]) -> Result<(u32, Qid), MtStatus> {
    if rest.is_empty() {
        let (f, _) = msg::walk(t.server, client, t.root_fid, &[])?;
        return Ok((f.ok_or(MTOS_ERR_BAD_FORMAT)?, t.root_qid));
    }
    let mut cur: Option<u32> = None;
    let mut qid = t.root_qid;
    for chunk in rest.chunks(MAXWELEM) {
        let r = msg::walk(t.server, client, cur.unwrap_or(t.root_fid), chunk);
        if let Some(c) = cur {
            let _ = msg::clunk(t.server, client, c);
        }
        let (f, w) = r?;
        cur = Some(f.ok_or(MTOS_ERR_NOT_FOUND)?);
        qid = *w.qids().last().ok_or(MTOS_ERR_BAD_FORMAT)?;
    }
    Ok((cur.ok_or(MTOS_ERR_NOT_FOUND)?, qid))
}

struct Walked {
    chan: ChannelId,
    sfid: u32,
    qid: Qid,
    union: Option<MountKey>,
}

impl Namespace {
    /// An empty namespace with cwd `\`.
    pub fn new(client: ClientId) -> Namespace {
        let mounts = new_table(MountTable::default());
        register(client, &mounts);
        Namespace { client, mounts, io: ProcessIoState::new() }
    }

    /// The namespace for a child process: the same table (MTOS_NS_SHARE), a
    /// copy with cloned root fids (MTOS_NS_COPY) or one holding only \srv
    /// (MTOS_NS_CLEAN). The child starts with this cwd and no fids.
    pub fn child(&self, client: ClientId, ns_flags: u32) -> Result<Namespace, MtStatus> {
        let mounts = match ns_flags {
            MTOS_NS_SHARE => self.mounts.clone(),
            MTOS_NS_COPY => new_table(self.copy_table()?),
            MTOS_NS_CLEAN => new_table(MountTable::default()),
            _ => return Err(MTOS_ERR_INVALID_ARG),
        };
        let io = ProcessIoState { cwd: self.io.cwd.clone(), drive_cwds: self.io.drive_cwds.clone(), fids: FidTable::default() };
        register(client, &mounts);
        let mut n = Namespace { client, mounts, io };
        let srv = SRV.load(Ordering::Acquire);
        if ns_flags == MTOS_NS_CLEAN
            && srv != 0
            && let Err(e) = n.mount(ChannelId(srv), "\\srv", MTOS_BIND_REPLACE, b"")
        {
            n.close();
            return Err(e);
        }
        Ok(n)
    }

    fn copy_table(&self) -> Result<MountTable, MtStatus> {
        let mut t = self.mounts.lock().clone();
        let mut done: Vec<(ChannelId, u32)> = Vec::new();
        for m in t.mounts.values_mut().flatten() {
            match msg::walk(m.server, KERNEL, m.root_fid, &[]) {
                Ok((Some(f), _)) => {
                    m.root_fid = f;
                    done.push((m.server, f));
                }
                r => {
                    for (c, f) in done {
                        let _ = msg::clunk(c, KERNEL, f);
                    }
                    return Err(r.err().unwrap_or(MTOS_ERR_BAD_FORMAT));
                }
            }
        }
        Ok(t)
    }

    /// Steps 4 and 5: longest mount prefix, then Twalk through its targets
    /// in order. The first complete walk wins; otherwise the last error
    /// other than not-found.
    fn walk_path(&self, client: ClientId, p: &Path) -> Result<Walked, MtStatus> {
        let keys = fold(&p.segments);
        let (key, targets, n) = {
            let mt = self.mounts.lock();
            let found = (0..=keys.len()).rev().find_map(|n| {
                let k = MountKey { root: p.root, segments: keys[..n].to_vec() };
                mt.mounts.get(&k).map(|t| (k, t.clone(), n))
            });
            found.ok_or(MTOS_ERR_NOT_FOUND)?
        };
        let rest: Vec<&str> = p.segments[n..].iter().map(String::as_str).collect();
        let union = (rest.is_empty() && targets.len() > 1).then_some(key);
        let mut err = MTOS_ERR_NOT_FOUND;
        for t in &targets {
            match walk_from(client, t, &rest) {
                Ok((sfid, qid)) => return Ok(Walked { chan: t.server, sfid, qid, union }),
                Err(MTOS_ERR_NOT_FOUND) => {}
                Err(e) => err = e,
            }
        }
        Err(err)
    }

    fn add(&mut self, f: Fid) -> Result<(MtFid, Qid), MtStatus> {
        let (chan, sfid, qid) = (f.chan, f.sfid, f.qid);
        match self.io.fids.insert(f) {
            Ok(id) => Ok((id, qid)),
            Err(e) => {
                let _ = msg::clunk(chan, self.client, sfid);
                Err(e)
            }
        }
    }

    /// Adds a fid already opened with mode on chan's server, such as a pipe
    /// end, and returns its number.
    pub fn insert(&mut self, chan: ChannelId, sfid: u32, qid: Qid, iounit: u32, mode: u8) -> Result<MtFid, MtStatus> {
        let max = msg::iounit(chan)?;
        let iounit = if iounit == 0 { max } else { iounit.min(max) };
        Ok(self.add(Fid { chan, sfid, qid, iounit, open: true, mode, expect_dir: false, union: None })?.0)
    }

    pub fn walk(&mut self, path: &str) -> Result<(MtFid, Qid), MtStatus> {
        let p = parse(path, &self.io)?;
        let w = self.walk_path(self.client, &p)?;
        let f = Fid { chan: w.chan, sfid: w.sfid, qid: w.qid, iounit: 0, open: false, mode: 0, expect_dir: p.expect_dir, union: w.union };
        self.add(f)
    }

    /// Opens fid and returns its iounit.
    pub fn open(&mut self, fid: MtFid, mode: u8) -> Result<u32, MtStatus> {
        let client = self.client;
        let f = self.io.fids.get_mut(fid)?;
        if f.open {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        if f.expect_dir && f.qid.kind & QID_DIR == 0 {
            return Err(MTOS_ERR_NOT_DIR);
        }
        let (qid, iounit) = msg::open(f.chan, client, f.sfid, mode)?;
        let max = msg::iounit(f.chan)?;
        f.open = true;
        f.mode = mode;
        f.qid = qid;
        f.iounit = if iounit == 0 { max } else { iounit.min(max) };
        Ok(f.iounit)
    }

    /// Creates name in directory dir and returns a new open fid for it;
    /// dir itself is left as it was (19A). In a union the entry goes to the
    /// first MTOS_BIND_CREATE target.
    pub fn create(&mut self, dir: MtFid, name: &str, mode: u8, kind: u8) -> Result<(MtFid, Qid, u32), MtStatus> {
        if !valid_name(name) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let d = self.io.fids.get(dir)?;
        let (chan, from) = match &d.union {
            Some(key) => {
                let mt = self.mounts.lock();
                let t = mt.mounts.get(key).and_then(|v| v.iter().find(|t| t.creatable)).ok_or(MTOS_ERR_ACCESS)?;
                (t.server, t.root_fid)
            }
            None => (d.chan, d.sfid),
        };
        let (c, _) = msg::walk(chan, self.client, from, &[])?;
        let c = c.ok_or(MTOS_ERR_BAD_FORMAT)?;
        let (qid, iounit) = match msg::create(chan, self.client, c, name, mode, kind) {
            Ok(r) => r,
            Err(e) => {
                let _ = msg::clunk(chan, self.client, c);
                return Err(e);
            }
        };
        let max = msg::iounit(chan)?;
        let iounit = if iounit == 0 { max } else { iounit.min(max) };
        let (id, qid) = self.add(Fid { chan, sfid: c, qid, iounit, open: true, mode, expect_dir: false, union: None })?;
        Ok((id, qid, iounit))
    }

    fn opened(&self, fid: MtFid) -> Result<&Fid, MtStatus> {
        let f = self.io.fids.get(fid)?;
        if !f.open {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        Ok(f)
    }

    /// Reads at most one iounit; an empty result is end of file.
    pub fn read(&self, fid: MtFid, offset: u64, count: u32) -> Result<Vec<u8>, MtStatus> {
        let f = self.opened(fid)?;
        msg::read(f.chan, self.client, f.sfid, offset, count.min(f.iounit))
    }

    /// Writes at most one iounit and returns how much the server took.
    pub fn write(&self, fid: MtFid, offset: u64, data: &[u8]) -> Result<u32, MtStatus> {
        let f = self.opened(fid)?;
        msg::write(f.chan, self.client, f.sfid, offset, &data[..data.len().min(f.iounit as usize)])
    }

    pub fn stat(&self, fid: MtFid) -> Result<Stat, MtStatus> {
        let f = self.io.fids.get(fid)?;
        msg::stat(f.chan, self.client, f.sfid)
    }

    pub fn wstat(&self, fid: MtFid, stat: &Stat) -> Result<(), MtStatus> {
        let f = self.io.fids.get(fid)?;
        msg::wstat(f.chan, self.client, f.sfid, stat)
    }

    pub fn shutdown(&self, fid: MtFid, how: u8) -> Result<(), MtStatus> {
        let f = self.io.fids.get(fid)?;
        msg::shutdown(f.chan, self.client, f.sfid, how)
    }

    pub fn clunk(&mut self, fid: MtFid) -> Result<(), MtStatus> {
        let f = self.io.fids.remove(fid)?;
        msg::clunk(f.chan, self.client, f.sfid)
    }

    /// Removes the file; fid is gone even if the server refuses.
    pub fn remove(&mut self, fid: MtFid) -> Result<(), MtStatus> {
        let f = self.io.fids.remove(fid)?;
        msg::remove(f.chan, self.client, f.sfid)
    }

    /// Gives this namespace its own copy of from's fid: a clone, opened the
    /// same way if the original is open.
    pub fn adopt(&mut self, from: &Namespace, fid: MtFid) -> Result<MtFid, MtStatus> {
        let f = from.io.fids.get(fid)?;
        let (c, _) = msg::walk(f.chan, self.client, f.sfid, &[])?;
        let c = c.ok_or(MTOS_ERR_BAD_FORMAT)?;
        let mut n = Fid { sfid: c, ..f.clone() };
        if f.open {
            match msg::open(f.chan, self.client, c, f.mode) {
                Ok((qid, _)) => n.qid = qid,
                Err(e) => {
                    let _ = msg::clunk(f.chan, self.client, c);
                    return Err(e);
                }
            }
        }
        Ok(self.add(n)?.0)
    }

    /// Clunks every fid and lets go of the mount table, clunking its roots
    /// if no other namespace shares it. The namespace is empty afterwards.
    pub fn close(&mut self) {
        let client = self.client;
        TABLES.lock().remove(&client);
        for (_, f) in core::mem::take(&mut self.io.fids.fids) {
            let _ = msg::clunk(f.chan, client, f.sfid);
        }
        let mounts = core::mem::replace(&mut self.mounts, new_table(MountTable::default()));
        if Arc::strong_count(&mounts) > 1 {
            return;
        }
        let t = core::mem::take(&mut mounts.lock().mounts);
        for m in t.into_values().flatten() {
            let _ = msg::clunk(m.server, KERNEL, m.root_fid);
        }
    }

    pub fn set_cwd(&mut self, path: &str) -> Result<(), MtStatus> {
        let p = parse(path, &self.io)?;
        let w = self.walk_path(self.client, &p)?;
        let _ = msg::clunk(w.chan, self.client, w.sfid);
        if w.qid.kind & QID_DIR == 0 {
            return Err(MTOS_ERR_NOT_DIR);
        }
        if let RootPrefix::Drive(d) = p.root {
            self.io.drive_cwds[(d - b'A') as usize] = Some(p.segments.clone());
        }
        self.io.cwd = CwdPath { root: p.root, segments: p.segments };
        Ok(())
    }

    pub fn cwd(&self) -> String {
        let c = &self.io.cwd;
        let mut s = String::new();
        if let RootPrefix::Drive(d) = c.root {
            s.push(d as char);
            s.push(':');
        }
        s.push(SEP);
        for (i, seg) in c.segments.iter().enumerate() {
            if i > 0 {
                s.push(SEP);
            }
            s.push_str(seg);
        }
        s
    }

    /// Snapshot bind (19A): dst gets src's resolved server and a clone of
    /// its fid as of now, not a link to the path.
    pub fn bind(&mut self, src: &str, dst: &str, mode: u32) -> Result<(), MtStatus> {
        let (key, how, creatable) = self.mount_point(dst, mode)?;
        let p = parse(src, &self.io)?;
        let w = self.walk_path(KERNEL, &p)?;
        let t = MountTarget { server: w.chan, root_fid: w.sfid, root_qid: w.qid, attach_args: Vec::new(), creatable };
        self.install(key, how, t);
        Ok(())
    }

    /// Attaches to chan and mounts its root at dst.
    pub fn mount(&mut self, chan: ChannelId, dst: &str, mode: u32, attach_args: &[u8]) -> Result<(), MtStatus> {
        let (key, how, creatable) = self.mount_point(dst, mode)?;
        let (fid, qid) = msg::attach(chan, KERNEL, attach_args)?;
        let t = MountTarget { server: chan, root_fid: fid, root_qid: qid, attach_args: attach_args.to_vec(), creatable };
        self.install(key, how, t);
        Ok(())
    }

    fn mount_point(&self, dst: &str, mode: u32) -> Result<(MountKey, u32, bool), MtStatus> {
        let how = mode & !MTOS_BIND_CREATE;
        if how > MTOS_BIND_AFTER {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let p = parse(dst, &self.io)?;
        Ok((MountKey { root: p.root, segments: fold(&p.segments) }, how, mode & MTOS_BIND_CREATE != 0))
    }

    fn install(&mut self, key: MountKey, how: u32, t: MountTarget) {
        let old = {
            let mut mt = self.mounts.lock();
            let v = mt.mounts.entry(key).or_default();
            match how {
                MTOS_BIND_REPLACE => core::mem::replace(v, vec![t]),
                MTOS_BIND_BEFORE => {
                    v.insert(0, t);
                    Vec::new()
                }
                _ => {
                    v.push(t);
                    Vec::new()
                }
            }
        };
        for o in old {
            let _ = msg::clunk(o.server, KERNEL, o.root_fid);
        }
    }
}

#[cfg(test)]
mod tests;
