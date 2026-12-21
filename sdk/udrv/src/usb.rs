// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Class drivers over \srv\usb0 (sys-xhci.sys): the first device with a
//! given interface, its interrupt IN endpoint, and requests on its ep0.

use alloc::format;
use alloc::string::String;

use base_abi::{MTOS_BIND_REPLACE, MTOS_ERR_NOT_FOUND, MtStatus};
use base_proto::Stat;
use sdk_std::{Fid, OREAD, ORDWR};

// Where usb0 is mounted in the driver's namespace.
const USB: &str = "\\usb";

/// An interface of a USB device.
pub struct Iface {
    /// The device's directory, \usb\<slot>.
    pub dir: String,
    pub num: u8,
    /// The interface's first interrupt IN endpoint, ep<n>in, open.
    pub ep: Fid,
}

/// Mounts \srv\usb0 (MTOS_CAP_MOUNT) and finds the first device with an
/// interface of (class, subclass, protocol) and an interrupt IN endpoint.
pub fn find(class: (u8, u8, u8)) -> Result<Iface, MtStatus> {
    sdk_std::mount(&sdk_std::walk("\\srv\\usb0")?, USB, MTOS_BIND_REPLACE, b"")?;
    let list = sdk_std::open(USB, OREAD)?.read_to_end()?;
    let mut at = 0;
    while at < list.len() {
        let (st, n) = Stat::decode(&list[at..])?;
        at += n;
        let dir = format!("{USB}\\{}", st.name());
        let desc = sdk_std::open(&format!("{dir}\\desc"), OREAD)?.read_to_end()?;
        if let Some((num, ep)) = iface(&desc, class) {
            let ep = sdk_std::open(&format!("{dir}\\ep{}in", ep & 0xF), OREAD)?;
            return Ok(Iface { dir, num, ep });
        }
    }
    Err(MTOS_ERR_NOT_FOUND)
}

impl Iface {
    /// A class request to the interface with no data stage.
    pub fn request(&self, request: u8, value: u16) -> Result<(), MtStatus> {
        let [v0, v1] = value.to_le_bytes();
        let ep0 = sdk_std::open(&format!("{}\\ep0", self.dir), ORDWR)?;
        ep0.write_all(0, &[0x21, request, v0, v1, self.num, 0, 0, 0])
    }
}

// The number of the interface of class in desc (the device descriptor,
// then its configuration's) and its first interrupt IN endpoint.
fn iface(desc: &[u8], class: (u8, u8, u8)) -> Option<(u8, u8)> {
    let mut at = *desc.first()? as usize;
    let mut cur = None;
    while at + 2 <= desc.len() {
        let len = desc[at] as usize;
        if len < 2 || at + len > desc.len() {
            return None;
        }
        let d = &desc[at..at + len];
        match d[1] {
            4 if len >= 9 => cur = (d[3] == 0 && (d[5], d[6], d[7]) == class).then_some(d[2]),
            5 if len >= 7 && d[2] & 0x80 != 0 && d[3] & 3 == 3 => {
                if let Some(num) = cur {
                    return Some((num, d[2]));
                }
            }
            _ => {}
        }
        at += len;
    }
    None
}
