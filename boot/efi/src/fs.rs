// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reads whole files from the volume the loader was started from.

use core::ffi::c_void;
use core::ptr;

use crate::uefi::*;
use crate::{Fail, Mem, Pages};

const MAX_FILE: u64 = 256 * 1024 * 1024;

fn utf16(path: &str, out: &mut [u16; 128]) -> Result<(), Fail> {
    let mut n = 0;
    for c in path.encode_utf16() {
        if n + 1 >= out.len() {
            return Err(("path too long", 0));
        }
        out[n] = c;
        n += 1;
    }
    out[n] = 0;
    Ok(())
}

fn check(st: Status, what: &'static str) -> Result<(), Fail> {
    if st != SUCCESS {
        return Err((what, st as u64));
    }
    Ok(())
}

/// Reads path into fresh LoaderData pages.
pub fn read(mem: &Mem, image: Handle, path: &str) -> Result<Pages, Fail> {
    let bs = mem.bs;
    let mut li: *mut c_void = ptr::null_mut();
    check((bs.handle_protocol)(image, &LOADED_IMAGE_GUID, &mut li), "no loaded image protocol")?;
    // SAFETY: handle_protocol succeeded, so li points at the image's
    // EFI_LOADED_IMAGE_PROTOCOL.
    let dev = unsafe { (*(li as *const LoadedImage)).device_handle };
    let mut fs: *mut c_void = ptr::null_mut();
    check((bs.handle_protocol)(dev, &SIMPLE_FS_GUID, &mut fs), "boot volume has no file system")?;
    let fs = fs as *mut SimpleFileSystem;
    let mut root: *mut File = ptr::null_mut();
    // SAFETY: fs is the volume's SIMPLE_FILE_SYSTEM protocol; root and f below
    // are file handles the firmware returned and stay valid until closed.
    unsafe {
        check(((*fs).open_volume)(fs, &mut root), "cannot open volume")?;
        let mut name = [0u16; 128];
        utf16(path, &mut name)?;
        let mut f: *mut File = ptr::null_mut();
        let st = ((*root).open)(root, &mut f, name.as_ptr(), FILE_MODE_READ, 0);
        ((*root).close)(root);
        check(st, "file not found")?;
        let r = read_open(mem, f);
        ((*f).close)(f);
        r
    }
}

/// # Safety
/// f must be an open file handle.
unsafe fn read_open(mem: &Mem, f: *mut File) -> Result<Pages, Fail> {
    let mut info = [0u64; 64];
    let mut size = core::mem::size_of_val(&info);
    // SAFETY: info is a writable, 8-aligned buffer of size bytes.
    let st = unsafe { ((*f).get_info)(f, &FILE_INFO_GUID, &mut size, info.as_mut_ptr().cast()) };
    check(st, "cannot stat file")?;
    // SAFETY: get_info filled info with an EFI_FILE_INFO, which starts with
    // the FileInfo fields; info is 8-aligned.
    let len = unsafe { (*(info.as_ptr() as *const FileInfo)).file_size };
    if len == 0 || len > MAX_FILE {
        return Err(("bad file size", len));
    }
    let pages = mem.alloc(len)?;
    let mut done = 0u64;
    while done < len {
        let mut n = (len - done) as usize;
        // SAFETY: pages covers len bytes; the firmware writes at most n.
        let st = unsafe { ((*f).read)(f, &mut n, (pages.phys + done) as *mut u8) };
        check(st, "read failed")?;
        if n == 0 {
            return Err(("short read", done));
        }
        done += n as u64;
    }
    Ok(Pages { len, ..pages })
}
