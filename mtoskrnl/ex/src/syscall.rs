// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Mt* trap decoding (mtos.h v1). Arguments arrive in six registers
//! (amd64: rdi, rsi, rdx, r10, r8, r9); a MtStr or MtBuf takes two, a
//! pointer and a length. MTOS_SYS_CREATE, the only call needing more, takes
//! one pointer to a MtCreateArgs. Every user pointer is copied through
//! the HAL, which bounds it to the user half and turns faults into
//! MTOS_ERR_ACCESS.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use base_abi::*;
use base_proto::{ORDWR, Qid, Stat, valid_name};
use mtoskrnl_hal_core::{VirtAddr, cpu, user_range_ok};
use mtoskrnl_ke_ts::{self as ts, RING_SLOTS};
use mtoskrnl_ke_vm as vm;
use mtoskrnl_mm::{BackingPager, Section};
use mtoskrnl_msg::{self as msg, ChannelId};
use mtoskrnl_ns::{MtFid, Namespace};
use mtoskrnl_ps::{self as ps, Handle, Process, Startup};

const PATH_MAX: usize = 4096;
const IO_MAX: usize = 1024 * 1024;
const ARGC_MAX: usize = 1024;
// I/O ports one driver may be given.
const PORTS_MAX: usize = 64;

/// The \srv\ and \pipe\ channels, set at boot: MtMount, MtPostSrv
/// and MtPipe use those servers whatever the caller's namespace holds.
pub static SRV: AtomicU64 = AtomicU64::new(0);
pub static PIPE: AtomicU64 = AtomicU64::new(0);

fn chan(c: &AtomicU64) -> ChannelId {
    ChannelId(c.load(Ordering::Acquire))
}

pub struct Handler;

impl ts::SyscallHandler for Handler {
    fn syscall(&self, nr: u32, a: [u64; 6]) -> MtStatus {
        let r = match ps::current() {
            Some(t) => dispatch(&t.process, nr, a),
            None => Err(MTOS_ERR_ACCESS),
        };
        ps::exit_if_killed();
        r.err().unwrap_or(MTOS_OK)
    }
}

fn read_user(va: u64, len: usize) -> Result<Vec<u8>, MtStatus> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| MTOS_ERR_NO_MEM)?;
    v.resize(len, 0);
    cpu().copy_from_user(&mut v, VirtAddr(va as usize))?;
    Ok(v)
}

fn write_user(va: u64, data: &[u8]) -> Result<(), MtStatus> {
    if va == 0 {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    cpu().copy_to_user(VirtAddr(va as usize), data)
}

fn get_u32(va: u64) -> Result<u32, MtStatus> {
    let b = read_user(va, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    let mut a = [0; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// A MtStr: UTF-8, at most max bytes, no NUL (mtos.dll checks too).
fn user_str(ptr: u64, len: u64, max: usize) -> Result<String, MtStatus> {
    if len as usize > max {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let b = read_user(ptr, len as usize)?;
    let s = String::from_utf8(b).map_err(|_| MTOS_ERR_INVALID_ARG)?;
    if s.contains('\0') {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    Ok(s)
}

fn qid_bytes(q: Qid) -> [u8; 16] {
    let mut b = [0; 16];
    b[0] = q.kind;
    b[4..8].copy_from_slice(&q.version.to_le_bytes());
    b[8..16].copy_from_slice(&q.path.to_le_bytes());
    b
}

fn completion_bytes(c: &MtCompletion) -> [u8; 32] {
    let mut b = [0; 32];
    b[0..2].copy_from_slice(&c.tag.to_le_bytes());
    b[2] = c.op;
    b[3] = c.flags;
    b[4..8].copy_from_slice(&c.status.to_le_bytes());
    b[8..16].copy_from_slice(&c.user_data.to_le_bytes());
    b[16..24].copy_from_slice(&c.bytes.to_le_bytes());
    b[24..32].copy_from_slice(&c.reserved.to_le_bytes());
    b
}

/// Writes a variable-length result MtStat/MtGetCwd style: the length
/// always, the bytes only if they fit.
fn put_sized(out: u64, cap: u64, out_len: u64, data: &[u8]) -> Result<(), MtStatus> {
    write_user(out_len, &(data.len() as u64).to_le_bytes())?;
    if (cap as usize) < data.len() {
        return Err(MTOS_ERR_BUFFER_TOO_SMALL);
    }
    write_user(out, data)
}

/// Reads a file section's bytes through an open fid.
struct FidPager<'a> {
    ns: &'a Namespace,
    fid: u32,
}

impl BackingPager for FidPager<'_> {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus> {
        let d = self.ns.read(self.fid, offset, buf.len().min(u32::MAX as usize) as u32)?;
        let n = d.len().min(buf.len());
        buf[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
}

// Opens end name of the pipe directory dir into ns.
fn pipe_end(ns: &mut Namespace, c: ChannelId, dir: u32, name: &str) -> Result<MtFid, MtStatus> {
    let (f, _) = msg::walk(c, ns.client, dir, &[name])?;
    let f = f.ok_or(MTOS_ERR_NOT_FOUND)?;
    match msg::open(c, ns.client, f, ORDWR) {
        Ok((qid, iounit)) => ns.insert(c, f, qid, iounit, ORDWR),
        Err(e) => {
            let _ = msg::clunk(c, ns.client, f);
            Err(e)
        }
    }
}

/// MtPipe: the two ends of a new pipe, open read-write in ns.
pub fn pipe(ns: &mut Namespace) -> Result<(MtFid, MtFid), MtStatus> {
    let c = chan(&PIPE);
    let (dir, _) = msg::attach(c, ns.client, b"new")?;
    let r = pipe_end(ns, c, dir, "a").and_then(|a| match pipe_end(ns, c, dir, "b") {
        Ok(b) => Ok((a, b)),
        Err(e) => {
            let _ = ns.clunk(a);
            Err(e)
        }
    });
    let _ = msg::clunk(c, ns.client, dir);
    r
}

/// MtPostSrv (15A): \srv\name speaks base-proto through fid, a pipe
/// end, to whoever holds the other end.
pub fn post_srv(ns: &Namespace, name: &str, fid: MtFid) -> Result<(), MtStatus> {
    let f = ns.io.fids.get(fid)?;
    if f.chan != chan(&PIPE) || !valid_name(name) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let c = msg::open_channel(mtoskrnl_sv_pipe::post(f.sfid)?)?;
    mtoskrnl_sv_srv::publish(name, c)?;
    crate::boot::published(name, c)
}

/// MtMount: mounts the channel fid names in \srv\ at dst.
pub fn mount(ns: &mut Namespace, fid: MtFid, dst: &str, mode: u32, args: &[u8]) -> Result<(), MtStatus> {
    let f = ns.io.fids.get(fid)?;
    if f.chan != chan(&SRV) {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let c = mtoskrnl_sv_srv::channel(f.sfid)?;
    ns.mount(c, dst, mode, args)
}

fn handle(p: &Process, h: u64) -> Result<Handle, MtStatus> {
    p.state.lock().get(h)
}

fn startup(va: u64) -> Result<Startup, MtStatus> {
    let b = read_user(va, size_of::<MtStartupInfo>())?;
    if u32_at(&b, 0) != MTOS_API_VERSION {
        return Err(MTOS_ERR_ABI_MISMATCH);
    }
    let argc = u32_at(&b, 20) as usize;
    if argc > ARGC_MAX {
        return Err(MTOS_ERR_INVALID_ARG);
    }
    let arr = read_user(u64_at(&b, 24), argc * size_of::<MtStr>())?;
    let mut argv = Vec::new();
    let mut total = 0;
    for i in 0..argc {
        let len = u64_at(&arr, i * 16 + 8) as usize;
        total += len;
        if total > IO_MAX {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        argv.push(read_user(u64_at(&arr, i * 16), len)?);
    }
    Ok(Startup {
        flags: u32_at(&b, 4),
        argv,
        cwd: user_str(u64_at(&b, 32), u64_at(&b, 40), PATH_MAX)?,
        std: [u32_at(&b, 8), u32_at(&b, 12), u32_at(&b, 16)],
    })
}

fn dispatch(p: &Arc<Process>, nr: u32, a: [u64; 6]) -> Result<(), MtStatus> {
    match nr {
        MTOS_SYS_MOUNT => {
            if p.caps & MTOS_CAP_MOUNT == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            let dst = user_str(a[1], a[2], PATH_MAX)?;
            if a[5] as usize > PATH_MAX {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            let args = read_user(a[4], a[5] as usize)?;
            mount(&mut p.state.lock().ns, a[0] as u32, &dst, a[3] as u32, &args)
        }
        MTOS_SYS_POST_SRV => {
            let name = user_str(a[0], a[1], PATH_MAX)?;
            post_srv(&p.state.lock().ns, &name, a[2] as u32)
        }
        MTOS_SYS_PIPE => {
            if a[2] as u32 != MTOS_PIPE_STREAM {
                return Err(MTOS_ERR_UNSUPPORTED);
            }
            let mut st = p.state.lock();
            let (x, y) = pipe(&mut st.ns)?;
            let r = write_user(a[0], &x.to_le_bytes()).and_then(|_| write_user(a[1], &y.to_le_bytes()));
            if r.is_err() {
                let _ = st.ns.clunk(x);
                let _ = st.ns.clunk(y);
            }
            r
        }
        MTOS_SYS_BIND => {
            let src = user_str(a[0], a[1], PATH_MAX)?;
            let dst = user_str(a[2], a[3], PATH_MAX)?;
            p.state.lock().ns.bind(&src, &dst, a[4] as u32)
        }
        MTOS_SYS_WALK => {
            let path = user_str(a[0], a[1], PATH_MAX)?;
            if a[2] != 0 {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            let mut st = p.state.lock();
            let (fid, qid) = st.ns.walk(&path)?;
            let r = write_user(a[3], &fid.to_le_bytes()).and_then(|_| write_user(a[4], &qid_bytes(qid)));
            if r.is_err() {
                let _ = st.ns.clunk(fid);
            }
            r
        }
        MTOS_SYS_OPEN => {
            let iounit = p.state.lock().ns.open(a[0] as u32, a[1] as u8)?;
            write_user(a[2], &iounit.to_le_bytes())
        }
        MTOS_SYS_CREATE => {
            let b = read_user(a[0], size_of::<MtCreateArgs>())?;
            let name = user_str(u64_at(&b, 8), u64_at(&b, 16), PATH_MAX)?;
            let mut st = p.state.lock();
            let (fid, qid, iounit) = st.ns.create(u32_at(&b, 0), &name, b[4], b[5])?;
            let r = write_user(u64_at(&b, 24), &fid.to_le_bytes())
                .and_then(|_| write_user(u64_at(&b, 32), &qid_bytes(qid)))
                .and_then(|_| write_user(u64_at(&b, 40), &iounit.to_le_bytes()));
            if r.is_err() {
                let _ = st.ns.clunk(fid);
            }
            r
        }
        MTOS_SYS_READ => {
            let n = (a[3] as usize).min(IO_MAX) as u32;
            let d = p.state.lock().ns.read(a[0] as u32, a[1], n)?;
            write_user(a[2], &d)?;
            write_user(a[4], &(d.len() as u64).to_le_bytes())
        }
        MTOS_SYS_WRITE => {
            let d = read_user(a[2], (a[3] as usize).min(IO_MAX))?;
            let n = p.state.lock().ns.write(a[0] as u32, a[1], &d)?;
            write_user(a[4], &(n as u64).to_le_bytes())
        }
        MTOS_SYS_STAT => {
            let s = p.state.lock().ns.stat(a[0] as u32)?;
            let mut b = vec![0; s.wire_len()];
            s.encode(&mut b)?;
            put_sized(a[1], a[2], a[3], &b)
        }
        MTOS_SYS_WSTAT => {
            let b = read_user(a[1], (a[2] as usize).min(PATH_MAX))?;
            let (s, _) = Stat::decode(&b)?;
            p.state.lock().ns.wstat(a[0] as u32, &s)
        }
        MTOS_SYS_REMOVE => p.state.lock().ns.remove(a[0] as u32),
        MTOS_SYS_CLUNK => p.state.lock().ns.clunk(a[0] as u32),
        MTOS_SYS_SHUTDOWN => p.state.lock().ns.shutdown(a[0] as u32, a[1] as u8),
        MTOS_SYS_SET_CWD => {
            let path = user_str(a[0], a[1], PATH_MAX)?;
            p.state.lock().ns.set_cwd(&path)
        }
        MTOS_SYS_GET_CWD => {
            let s = p.state.lock().ns.cwd();
            put_sized(a[0], a[1], a[2], s.as_bytes())
        }
        MTOS_SYS_READ_ASYNC | MTOS_SYS_WRITE_ASYNC => {
            let (chan, sfid, iounit) = {
                let st = p.state.lock();
                let f = st.ns.io.fids.get(a[0] as u32)?;
                if !f.open {
                    return Err(MTOS_ERR_INVALID_ARG);
                }
                (f.chan, f.sfid, f.iounit)
            };
            let n = (a[3] as usize).min(iounit as usize);
            let data = if nr == MTOS_SYS_WRITE_ASYNC { read_user(a[2], n)? } else { Vec::new() };
            let tag = ts::ring_reserve()?;
            let r = if nr == MTOS_SYS_READ_ASYNC {
                msg::read_async(chan, p.client(), sfid, a[1], n as u32, tag, a[4], a[2])
            } else {
                msg::write_async(chan, p.client(), sfid, a[1], &data, tag, a[4])
            };
            if let Err(e) = r {
                ts::ring_cancel(tag);
                return Err(e);
            }
            write_user(a[5], &tag.to_le_bytes())
        }
        MTOS_SYS_FLUSH => msg::flush(p.client(), a[0] as u16),
        MTOS_SYS_WAIT_MANY => {
            let cap = (a[1] as usize).min(RING_SLOTS);
            if cap == 0 {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            let empty = MtCompletion { tag: 0, op: 0, flags: 0, status: 0, user_data: 0, bytes: 0, reserved: 0 };
            let mut cs = vec![empty; cap];
            let n = ts::wait_many(&mut cs, a[2])?;
            let tid = ts::current();
            let mut out = Vec::with_capacity(n * 32);
            for c in &mut cs[..n] {
                if let Some(b) = msg::take_bounce(tid, c.tag) {
                    if write_user(b.dest, &b.data).is_err() {
                        c.status = MTOS_ERR_ACCESS;
                        c.bytes = 0;
                    }
                }
                out.extend_from_slice(&completion_bytes(c));
            }
            write_user(a[0], &out)?;
            write_user(a[3], &(n as u32).to_le_bytes())
        }
        MTOS_SYS_CREATE_PROCESS => {
            let s = startup(a[1])?;
            let (h, _) = ps::create_process(p, a[0] as u32, &s, a[2] as u32, a[3] as u32)?;
            write_user(a[4], &h.to_le_bytes())
        }
        MTOS_SYS_WAIT_PROCESS => {
            let Handle::Process(c) = handle(p, a[0])? else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            let code = ps::wait_process(&c, a[1])?;
            write_user(a[2], &code.to_le_bytes())
        }
        MTOS_SYS_EXIT_PROCESS => ps::exit_process(a[0] as i32),
        MTOS_SYS_CREATE_THREAD => {
            let h = ps::create_thread(p, a[0] as usize, a[1] as usize, a[2] as usize)?;
            write_user(a[3], &h.to_le_bytes())
        }
        MTOS_SYS_WAIT_THREAD => {
            let Handle::Thread(t) = handle(p, a[0])? else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            let code = ps::wait_thread(&t, a[1])?;
            write_user(a[2], &code.to_le_bytes())
        }
        MTOS_SYS_EXIT_THREAD => ps::exit_thread(a[0] as i32),
        MTOS_SYS_CLOSE_HANDLE => p.state.lock().close(a[0]),
        MTOS_SYS_SET_THREAD_POINTER => {
            if !user_range_ok(VirtAddr(a[0] as usize), 0) {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            ts::set_tp(a[0] as usize);
            Ok(())
        }
        MTOS_SYS_WAIT_ADDRESS => {
            let (va, expected) = (a[0], a[1] as u32);
            // Fault here, not under the scheduler lock.
            get_u32(va)?;
            let same = || get_u32(va) == Ok(expected);
            ts::futex_wait(p.pid, va as usize, a[2] as u32, &same, a[3])
        }
        MTOS_SYS_WAKE_ADDRESS => ts::futex_wake(p.pid, a[0] as usize, a[1] as u32, a[2] as u32).map(|_| ()),
        MTOS_SYS_RESERVE_RANGE => {
            let base = p.state.lock().space()?.reserve(a[0] as usize, a[1] as usize)?;
            write_user(a[2], &(base as u64).to_le_bytes())
        }
        MTOS_SYS_CREATE_SECTION => {
            let (size, prot, fid) = (a[0], a[1] as u32, a[2] as u32);
            let mut st = p.state.lock();
            let s = if fid == MTOS_INVALID_FID {
                Section::anon(size, prot)?
            } else {
                let f = st.ns.io.fids.get(fid)?;
                if !f.open || f.mode & 3 == base_proto::OWRITE {
                    return Err(MTOS_ERR_ACCESS);
                }
                let size = if size == 0 { st.ns.stat(fid)?.size } else { size };
                Section::file(size, prot, &mut FidPager { ns: &st.ns, fid })?
            };
            let h = st.insert(Handle::Section(s))?;
            drop(st);
            write_user(a[3], &h.to_le_bytes())
        }
        MTOS_SYS_MAP_VIEW => {
            let Handle::Section(s) = handle(p, a[0])? else {
                return Err(MTOS_ERR_INVALID_ARG);
            };
            let desired = (a[4] != 0).then_some(a[4] as usize);
            let va = p.state.lock().space()?.map(&s, a[1], a[2] as usize, a[3] as u32, desired)?;
            write_user(a[5], &(va as u64).to_le_bytes())
        }
        MTOS_SYS_UNMAP_VIEW => p.state.lock().space()?.unmap(a[0] as usize, a[1] as usize),
        MTOS_SYS_PROTECT_VIEW => p.state.lock().space()?.protect(a[0] as usize, a[1] as usize, a[2] as u32),
        MTOS_SYS_MAP_RING => {
            if a[1] != 0 {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            let (va, len) = p.state.lock().space()?.map_ring(a[0])?;
            write_user(a[2], &(va as u64).to_le_bytes())?;
            write_user(a[3], &(len as u64).to_le_bytes())
        }
        MTOS_SYS_QUERY_TIME => {
            if a[0] != 0 {
                write_user(a[0], &cpu().monotonic_ns().to_le_bytes())?;
            }
            // No wall clock until a time source exists: 0.
            if a[1] != 0 {
                write_user(a[1], &0u64.to_le_bytes())?;
            }
            Ok(())
        }
        MTOS_SYS_GET_RANDOM => {
            let mut b = vec![0; (a[1] as usize).min(IO_MAX)];
            cpu().get_random(&mut b)?;
            write_user(a[0], &b)
        }
        MTOS_SYS_LOAD_DRIVER => {
            if p.caps & MTOS_CAP_LOAD_DRV == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            if a[2] as usize > IO_MAX || a[4] % 2 != 0 || a[4] as usize > PORTS_MAX * 2 {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            let cfg = read_user(a[1], a[2] as usize)?;
            let ports: Vec<u16> = read_user(a[3], a[4] as usize)?.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            let bytes = {
                let st = p.state.lock();
                let f = st.ns.io.fids.get(a[0] as u32)?;
                if !f.open || f.mode & 3 != base_proto::OREAD {
                    return Err(MTOS_ERR_ACCESS);
                }
                ps::read_all(&st.ns, a[0] as u32)?
            };
            let id = mtoskrnl_drv::load(&bytes, &cfg, &ports)?;
            write_user(a[5], &id.to_le_bytes())
        }
        MTOS_SYS_UNLOAD_DRIVER => {
            if p.caps & MTOS_CAP_LOAD_DRV == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            if a[1] as u32 & !MTOS_UNLOAD_FORCE != 0 {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            mtoskrnl_drv::unload(a[0] as u32, a[1] as u32 & MTOS_UNLOAD_FORCE != 0)
        }
        // Ring 3 drivers (32A): device registers anywhere but RAM, and DMA
        // memory no IOMMU fences off.
        MTOS_SYS_MAP_DEVICE => {
            if p.caps & MTOS_CAP_HW_ACCESS == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            if vm::is_ram(a[0], a[1]) {
                return Err(MTOS_ERR_ACCESS);
            }
            let va = p.state.lock().space()?.map_device(a[0], a[1] as usize)?;
            write_user(a[2], &(va as u64).to_le_bytes())
        }
        MTOS_SYS_ALLOC_DMA => {
            if p.caps & MTOS_CAP_HW_ACCESS == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            let (va, pa) = p.state.lock().space()?.alloc_dma(a[0] as usize, a[1])?;
            write_user(a[2], &(va as u64).to_le_bytes())?;
            write_user(a[3], &pa.to_le_bytes())
        }
        MTOS_SYS_SYNC_DMA => {
            if p.caps & MTOS_CAP_HW_ACCESS == 0 {
                return Err(MTOS_ERR_ACCESS);
            }
            p.state.lock().space()?.sync_dma(a[0] as usize, a[1] as usize, a[2] != 0)
        }
        _ => Err(MTOS_ERR_UNSUPPORTED),
    }
}
