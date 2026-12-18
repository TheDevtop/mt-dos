// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! sys-test.sys: the smallest real driver, for the loader's tests. It
//! publishes \srv\test, a root holding one file, hello.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use base_abi::{DOS_ERR_ACCESS, DOS_ERR_NO_MEM, DOS_ERR_NOT_FOUND, DOS_ERR_UNSUPPORTED, DOS_OK, DosStatus, MT_KIND_SYS};
use base_kabi::{ByteSlice, DriverVtable, HostApi, KDRV_ABI_VERSION};
use base_proto::{MAX_MSIZE, Msg, QID_DIR, QID_FILE, Qid, STAT_READ, Stat, WalkResult, decode, dir_read, encode};

const NAME: &[u8; 8] = b"sys-test";
const HELLO: &[u8] = b"hello from a driver";
const ROOT: Qid = Qid { kind: QID_DIR, version: 0, path: 0 };
const FILE: Qid = Qid { kind: QID_FILE, version: 0, path: 1 };
const FIDS: usize = 32;

// The MT_KIND_SYS note (mtdos-design.md §7.2): sys.ld puts entry_offset
// between head and tail. descsz = 4 + 8 + 4 + 2 + name.
const DESCSZ: u32 = 18 + NAME.len() as u32;

const fn head() -> [u8; 24] {
    let mut b = [0u8; 24];
    let w = [7u32.to_le_bytes(), DESCSZ.to_le_bytes(), MT_KIND_SYS.to_le_bytes()];
    let mut i = 0;
    while i < 12 {
        b[i] = w[i / 4][i % 4];
        i += 1;
    }
    let n = *b"MT-DOS\0\0";
    while i < 20 {
        b[i] = n[i - 12];
        i += 1;
    }
    let v = KDRV_ABI_VERSION.to_le_bytes();
    while i < 24 {
        b[i] = v[i - 20];
        i += 1;
    }
    b
}

const fn tail() -> [u8; 16] {
    let mut b = [0u8; 16];
    b[4] = NAME.len() as u8;
    let mut i = 0;
    while i < NAME.len() {
        b[6 + i] = NAME[i];
        i += 1;
    }
    b
}

#[unsafe(link_section = ".mtdrv.head")]
#[used]
static HEAD: [u8; 24] = head();
#[unsafe(link_section = ".mtdrv.tail")]
#[used]
static TAIL: [u8; 16] = tail();

static HOST: AtomicPtr<HostApi> = AtomicPtr::new(core::ptr::null_mut());

// Lives in host pool: what the kernel's resource audit should see.
struct State {
    busy: AtomicBool,
    // (fid, at the file) per slot in use.
    fids: [Option<(u32, bool)>; FIDS],
}

fn host() -> &'static HostApi {
    // SAFETY: set by mt_driver_entry before any other entry point runs;
    // the kernel keeps HostApi alive while the driver is loaded.
    unsafe { &*HOST.load(Ordering::Acquire) }
}

fn log(s: &str) {
    let h = host();
    (h.log)(h.host_ctx, 0, ByteSlice { ptr: s.as_ptr(), len: s.len() });
}

impl State {
    fn get(&self, fid: u32) -> Result<bool, DosStatus> {
        self.fids.iter().flatten().find(|f| f.0 == fid).map(|f| f.1).ok_or(DOS_ERR_NOT_FOUND)
    }

    fn set(&mut self, fid: u32, file: bool) -> Result<(), DosStatus> {
        self.drop_fid(fid);
        let slot = self.fids.iter_mut().find(|f| f.is_none()).ok_or(DOS_ERR_NO_MEM)?;
        *slot = Some((fid, file));
        Ok(())
    }

    fn drop_fid(&mut self, fid: u32) {
        for f in self.fids.iter_mut() {
            if f.is_some_and(|f| f.0 == fid) {
                *f = None;
            }
        }
    }

    fn stat(file: bool) -> Stat {
        let mut s = Stat::new(if file { FILE } else { ROOT }, STAT_READ, if file { HELLO.len() as u64 } else { 0 }, 0);
        let _ = s.set_name(if file { "hello" } else { "" });
        s
    }

    // One request, its reply encoded into out.
    fn serve(&mut self, req: &[u8], out: &mut [u8]) -> usize {
        let Ok((h, m)) = decode(req, MAX_MSIZE) else {
            return 0;
        };
        let mut buf = [0u8; 256];
        let r = match m {
            Msg::Tattach { fid, .. } => self.set(fid, false).map(|_| Msg::Rattach { qid: ROOT }),
            Msg::Twalk { fid, new_fid, nwname, wname } => self.get(fid).and_then(|mut file| {
                let mut w = WalkResult::default();
                for n in &wname[..nwname as usize] {
                    if file || *n != "hello" {
                        break;
                    }
                    file = true;
                    w.wqid[w.nwqid as usize] = FILE;
                    w.nwqid += 1;
                }
                if nwname > 0 && w.nwqid == 0 {
                    return Err(DOS_ERR_NOT_FOUND);
                }
                if w.nwqid == nwname {
                    self.set(new_fid, file)?;
                }
                Ok(Msg::Rwalk(w))
            }),
            Msg::Topen { fid, .. } => self.get(fid).map(|f| Msg::Ropen { qid: if f { FILE } else { ROOT }, iounit: 0 }),
            Msg::Tread { fid, offset, count } => self.get(fid).and_then(|file| {
                let n = (count as usize).min(buf.len());
                let k = if file {
                    let d = &HELLO[(offset as usize).min(HELLO.len())..];
                    let k = d.len().min(n);
                    buf[..k].copy_from_slice(&d[..k]);
                    k
                } else {
                    dir_read(&[State::stat(true)], offset, &mut buf[..n])?
                };
                Ok(Msg::Rread { data: &buf[..k] })
            }),
            Msg::Tstat { fid } => self.get(fid).map(|f| Msg::Rstat(State::stat(f))),
            Msg::Tclunk { fid } => self.get(fid).map(|_| {
                self.drop_fid(fid);
                Msg::Rclunk
            }),
            Msg::Tremove { fid } => {
                self.drop_fid(fid);
                Err(DOS_ERR_ACCESS)
            }
            Msg::Tflush { .. } => Ok(Msg::Rflush),
            _ => Err(DOS_ERR_UNSUPPORTED),
        };
        let m = match r {
            Ok(m) => m,
            Err(status) => Msg::Rerror { status, diag: "" },
        };
        encode(h.tag, &m, out).unwrap_or(0)
    }
}

extern "C" fn on_msg(ctx: *mut c_void, _client: u64, chan: u64, tag: u16, req: ByteSlice) {
    // SAFETY: the kernel passes the request for the call's duration.
    let req = unsafe { core::slice::from_raw_parts(req.ptr, req.len) };
    // SAFETY: ctx is our State (mt_driver_entry), alive until on_unload.
    let st = unsafe { &mut *(ctx as *mut State) };
    while st.busy.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let mut out = [0u8; 512];
    let n = st.serve(req, &mut out);
    st.busy.store(false, Ordering::Release);
    let h = host();
    (h.reply_msg)(h.host_ctx, chan, tag, ByteSlice { ptr: out.as_ptr(), len: n });
}

// Every request is answered at once: nothing to flush.
extern "C" fn on_flush(_: *mut c_void, _: u64, _: u16) {}

extern "C" fn on_reply(_: *mut c_void, _: u64, _: u16, _: ByteSlice) {}

extern "C" fn on_unload(ctx: *mut c_void) -> u32 {
    let h = host();
    (h.dealloc)(h.host_ctx, ctx as *mut u8, size_of::<State>(), align_of::<State>());
    log("bye");
    DOS_OK
}

/// The driver's entry (base_kabi::DriverEntryFn).
///
/// # Safety
/// The kernel calls it once, with a valid HostApi and a vtable to fill.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mt_driver_entry(host: *const HostApi, _cfg: ByteSlice, out: *mut DriverVtable) -> u32 {
    HOST.store(host as *mut HostApi, Ordering::Release);
    let h = self::host();
    let st = (h.alloc)(h.host_ctx, size_of::<State>(), align_of::<State>(), true) as *mut State;
    if st.is_null() {
        return DOS_ERR_NO_MEM;
    }
    // SAFETY: st is a fresh block of State's size and alignment.
    unsafe { st.write(State { busy: AtomicBool::new(false), fids: [None; FIDS] }) };
    let mut chan = 0u64;
    let name = b"test";
    let r = (h.publish_endpoint)(h.host_ctx, ByteSlice { ptr: name.as_ptr(), len: name.len() }, &mut chan);
    if r != DOS_OK {
        return r;
    }
    let vt = DriverVtable { abi_version: KDRV_ABI_VERSION, drv_ctx: st as *mut c_void, on_msg, on_flush, on_reply, on_unload };
    // SAFETY: out is the kernel's vtable to fill (contract above).
    unsafe { out.write(vt) };
    log("hello");
    DOS_OK
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
