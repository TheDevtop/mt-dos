// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Device-tree firmware support over base_rtl::fdt. Every address it
//! returns is a CPU physical address, translated through the buses above.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_abi::{MTOS_ERR_BAD_FORMAT, MtStatus};
use base_bootabi::EarlyUartKind;
use base_rtl::fdt::{self, str_prop};

pub use base_rtl::fdt::{Fdt, Node, parse};

fn uart_kind(n: &Node) -> Option<EarlyUartKind> {
    if n.is_compatible("arm,pl011") {
        return Some(EarlyUartKind::Pl011);
    }
    if n.is_compatible("brcm,bcm2835-aux-uart") {
        return Some(EarlyUartKind::MiniUart);
    }
    None
}

/// n's first reg window: physical address and size.
pub fn reg(t: &Fdt, n: &Node) -> Option<(u64, u64)> {
    let (a, size) = n.reg().next()?;
    Some((t.translate(n, a)?, size))
}

/// The early console UART: /chosen stdout-path if it names a UART we can
/// drive, else the first PL011 or Mini UART in the tree.
pub fn early_uart(t: &Fdt) -> Option<(EarlyUartKind, u64)> {
    let n = t
        .stdout()
        .filter(|n| uart_kind(n).is_some())
        .or_else(|| t.nodes().find(|n| uart_kind(n).is_some()))?;
    Some((uart_kind(&n)?, reg(t, &n)?.0))
}

/// The GICv2 distributor and CPU interface base addresses.
pub fn gic(t: &Fdt) -> Option<(u64, u64)> {
    let n = t.nodes().find(|n| n.is_compatible("arm,gic-400") || n.is_compatible("arm,cortex-a15-gic"))?;
    let mut r = n.reg();
    let (d, c) = (r.next()?.0, r.next()?.0);
    Some((t.translate(&n, d)?, t.translate(&n, c)?))
}

/// The PSCI conduit, "smc" or "hvc", if the firmware offers PSCI 0.2 or
/// later (the function IDs are then the standard ones).
pub fn psci<'a>(t: &Fdt<'a>) -> Option<&'a str> {
    let n = t.nodes().find(|n| n.is_compatible("arm,psci-0.2") || n.is_compatible("arm,psci-1.0"))?;
    let m = str_prop(n.prop("method")?)?;
    matches!(m, "smc" | "hvc").then_some(m)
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
    fn qemu_virt() {
        let blob = include_bytes!("../testdata/qemu-virt.dtb");
        let t = fdt::parse(blob).unwrap();
        assert_eq!(early_uart(&t), Some((EarlyUartKind::Pl011, 0x0900_0000)));
        assert!(t.find_compatible("virtio,mmio").is_some());
        assert_eq!(gic(&t), Some((0x0800_0000, 0x0801_0000)));
        assert_eq!(psci(&t), Some("hvc"));
    }

    // The Raspberry Pi firmware's bcm2711-rpi-400.dtb: its devices sit
    // behind /soc and /scb, whose ranges move them up to 0xfc000000.
    #[test]
    fn rpi_400() {
        let blob = include_bytes!("../testdata/bcm2711-rpi-400.dtb");
        let t = fdt::parse(blob).unwrap();
        assert_eq!(early_uart(&t), Some((EarlyUartKind::MiniUart, 0xfe21_5040)));
        assert_eq!(gic(&t), Some((0xff84_1000, 0xff84_2000)));
        assert_eq!(psci(&t), None);
        let pcie = t.find_compatible("brcm,bcm2711-pcie").unwrap();
        assert_eq!(reg(&t, &pcie), Some((0xfd50_0000, 0x9310)));
    }
}
