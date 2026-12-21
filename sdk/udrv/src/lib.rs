// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ring 3 drivers, udrv-*.exe, on sdk-std: the device sm.exe hands a
//! driver in its arguments, the device's registers and DMA memory as safe
//! types (MTOS_CAP_HW_ACCESS, 32A: no IOMMU fences the DMA off), and the
//! loop that serves a base-proto Server through a pipe posted in \srv\
//! (15A); for class drivers the devices of \srv\usb0, and for NICs the
//! \srv\ether<n> files the kernel attaches to \net\. A driver is an
//! ordinary exe!, #![forbid(unsafe_code)].

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

pub mod ether;
mod hw;
pub mod usb;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_INVALID_ARG, MtStatus};
use base_proto::{ClientId, HEADER_LEN, ReqCtx, Server};

pub use hw::{Dma, Mmio};

/// What sm.exe gives a driver as arguments: srv=<name>, then a reg=<addr>,<len>
/// per register window and an irq=<intid> per interrupt of its device (hex
/// with 0x, or decimal), then the entry's cfg words.
#[derive(Default)]
pub struct Device {
    pub srv: String,
    pub reg: Vec<(u64, u64)>,
    pub irq: Vec<u32>,
    pub cfg: Vec<String>,
}

fn num(s: &str) -> Result<u64, MtStatus> {
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16),
        None => s.parse(),
    }
    .map_err(|_| MTOS_ERR_INVALID_ARG)
}

impl Device {
    /// The device in this process's arguments.
    pub fn from_args() -> Result<Device, MtStatus> {
        Device::parse(sdk_std::args().skip(1))
    }

    fn parse<'a>(args: impl Iterator<Item = &'a str>) -> Result<Device, MtStatus> {
        let mut d = Device::default();
        for a in args {
            match a.split_once('=') {
                Some(("srv", v)) => d.srv = v.into(),
                Some(("reg", v)) => {
                    let (addr, len) = v.split_once(',').ok_or(MTOS_ERR_INVALID_ARG)?;
                    d.reg.push((num(addr)?, num(len)?));
                }
                Some(("irq", v)) => d.irq.push(u32::try_from(num(v)?).map_err(|_| MTOS_ERR_INVALID_ARG)?),
                _ => d.cfg.push(a.into()),
            }
        }
        if d.srv.is_empty() {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        Ok(d)
    }
}

/// Posts \srv\<name> and serves s through it, one request at a time,
/// until the pipe ends (the name is removed). Every client comes through
/// the one pipe, its fids and tags made unique by the kernel, so s sees
/// them all as one client.
pub fn serve(name: &str, s: &mut dyn Server) -> Result<(), MtStatus> {
    let (a, b) = sdk_std::pipe()?;
    sdk_std::post_srv(name, &b)?;
    drop(b);
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = a.read(0, &mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= HEADER_LEN {
            let size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if size < HEADER_LEN {
                return Err(MTOS_ERR_INVALID_ARG);
            }
            if buf.len() < size {
                break;
            }
            let req: Vec<u8> = buf.drain(..size).collect();
            let tag = u16::from_le_bytes([req[5], req[6]]);
            let r = base_proto::serve(s, ReqCtx { client: ClientId(0), tag }, &req);
            a.write_all(0, &r)?;
        }
    }
}

