// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Device-tree firmware support over base_rtl::fdt.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_abi::{MTOS_ERR_BAD_FORMAT, MtStatus};
use base_bootabi::EarlyUartKind;
use base_rtl::fdt::{self, Fdt, Node};

fn uart_kind(n: &Node) -> Option<EarlyUartKind> {
    if n.is_compatible("arm,pl011") {
        return Some(EarlyUartKind::Pl011);
    }
    if n.is_compatible("brcm,bcm2835-aux-uart") {
        return Some(EarlyUartKind::MiniUart);
    }
    None
}

/// The early console UART: /chosen stdout-path if it names a UART we can
/// drive, else the first PL011 or Mini UART in the tree.
pub fn early_uart(t: &Fdt) -> Option<(EarlyUartKind, u64)> {
    let n = t
        .stdout()
        .filter(|n| uart_kind(n).is_some())
        .or_else(|| t.nodes().find(|n| uart_kind(n).is_some()))?;
    let (base, _) = n.reg().next()?;
    Some((uart_kind(&n)?, base))
}

/// The GICv2 distributor and CPU interface base addresses.
pub fn gic(t: &Fdt) -> Option<(u64, u64)> {
    let n = t.nodes().find(|n| n.is_compatible("arm,gic-400") || n.is_compatible("arm,cortex-a15-gic"))?;
    let mut r = n.reg();
    Some((r.next()?.0, r.next()?.0))
}

/// The DTB at hhdm + phys.
///
/// # Safety
/// The blob must lie in RAM mapped at hhdm + phys and stay unmodified while
/// the returned Fdt is in use.
pub unsafe fn from_hhdm(phys: u64, hhdm: u64) -> Result<Fdt<'static>, MtStatus> {
    let va = hhdm.checked_add(phys).ok_or(MTOS_ERR_BAD_FORMAT)? as usize;
    // SAFETY: the caller guarantees the header is mapped.
    let hdr = unsafe { core::slice::from_raw_parts(va as *const u8, 8) };
    let total = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    // SAFETY: the caller guarantees the whole blob (totalsize bytes) is mapped.
    fdt::parse(unsafe { core::slice::from_raw_parts(va as *const u8, total) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qemu_virt_uart() {
        let blob = include_bytes!("../testdata/qemu-virt.dtb");
        let t = fdt::parse(blob).unwrap();
        assert_eq!(early_uart(&t), Some((EarlyUartKind::Pl011, 0x0900_0000)));
        assert!(t.find_compatible("virtio,mmio").is_some());
        assert_eq!(gic(&t), Some((0x0800_0000, 0x0801_0000)));
    }
}
