// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Child processes and kernel drivers.

use alloc::vec::Vec;

use base_abi::{MTOS_API_VERSION, MTOS_ERR_TIMEOUT, MTOS_TIMEOUT_INFINITE, MtStartupInfo, MtStatus, MtStr};

use crate::Fid;
use crate::ffi::{self, buf, ok, str};

/// A child process, its handle closed when dropped.
pub struct Process(u64);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = ffi::MtCloseHandle(self.0);
    }
}

impl Process {
    /// Starts exe (opened OREAD) with args, argv[0] first, and stdio as
    /// its stdin, stdout and stderr fids (MTOS_INVALID_FID for none). The
    /// child starts in this process's cwd; ns_flags is MTOS_NS_SHARE, _COPY
    /// or _CLEAN, and it gets the capabilities in both cap_mask and this
    /// process's.
    pub fn spawn(exe: &Fid, args: &[&str], stdio: [u32; 3], ns_flags: u32, cap_mask: u32) -> Result<Process, MtStatus> {
        let argv: Vec<MtStr> = args.iter().map(|a| str(a)).collect();
        let info = MtStartupInfo {
            abi_version: MTOS_API_VERSION,
            flags: 0,
            stdin_fid: stdio[0],
            stdout_fid: stdio[1],
            stderr_fid: stdio[2],
            argc: argv.len() as u32,
            argv: argv.as_ptr() as usize,
            cwd: MtStr { ptr: 0, len: 0 },
            cap_mask,
            reserved0: 0,
        };
        let mut h = 0;
        // SAFETY: info, argv and the strings it points at are live for
        // the call; the kernel copies them.
        ok(unsafe { ffi::MtCreateProcess(exe.raw(), &info, ns_flags, cap_mask, &mut h) })?;
        Ok(Process(h))
    }

    /// Waits for the process to end; returns its exit code.
    pub fn wait(&self) -> Result<i32, MtStatus> {
        let mut code = 0;
        // SAFETY: code is live for the call.
        ok(unsafe { ffi::MtWaitProcess(self.0, MTOS_TIMEOUT_INFINITE, &mut code) })?;
        Ok(code)
    }

    /// Waits up to timeout_ns: the exit code, or None while it still runs.
    pub fn wait_timeout(&self, timeout_ns: u64) -> Result<Option<i32>, MtStatus> {
        let mut code = 0;
        // SAFETY: code is live for the call.
        match ok(unsafe { ffi::MtWaitProcess(self.0, timeout_ns, &mut code) }) {
            Ok(()) => Ok(Some(code)),
            Err(MTOS_ERR_TIMEOUT) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// MtLoadDriver: sys (opened OREAD) with cfg, allowed the I/O ports
/// ports. Returns the driver id.
pub fn load_driver(sys: &Fid, cfg: &[u8], ports: &[u16]) -> Result<u32, MtStatus> {
    let p: Vec<u8> = ports.iter().flat_map(|p| p.to_le_bytes()).collect();
    let mut id = 0;
    // SAFETY: cfg, p and id are live for the call.
    ok(unsafe { ffi::MtLoadDriver(sys.raw(), buf(cfg), buf(&p), &mut id) })?;
    Ok(id)
}

/// MtUnloadDriver: flags is 0 or MTOS_UNLOAD_FORCE.
pub fn unload_driver(id: u32, flags: u32) -> Result<(), MtStatus> {
    ok(ffi::MtUnloadDriver(id, flags))
}
