// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Device-tree firmware support over base_rtl::fdt. Every address it
//! returns is a CPU physical address, translated through the buses above.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_BAD_FORMAT, MtStatus};
use base_bootabi::EarlyUartKind;
use base_rtl::fdt::{self, MAX_DEPTH, str_prop};
use mtoskrnl_hal_core::{DtDevice, DtIrq};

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

/// The generic ECAM PCI host (QEMU virt's): its config space, physical
/// address and size, and the bus at its start.
pub fn ecam(t: &Fdt) -> Option<(u64, u64, u8)> {
    let n = t.find_compatible("pci-host-ecam-generic")?;
    let (pa, len) = reg(t, &n)?;
    let first = n.prop("bus-range").filter(|b| b.len() >= 4).map_or(0, |b| b[3]);
    Some((pa, len, first))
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

fn is_gic(n: &Node) -> bool {
    n.is_compatible("arm,gic-400") || n.is_compatible("arm,cortex-a15-gic")
}

// Cell i of a property value.
fn cell(v: &[u8], i: usize) -> Option<u32> {
    let c = v.get(i * 4..i * 4 + 4)?;
    Some(u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
}

fn enabled(n: &Node) -> bool {
    n.prop("status").and_then(str_prop).is_none_or(|s| s == "okay" || s == "ok")
}

/// The GICv2 distributor and CPU interface base addresses.
pub fn gic(t: &Fdt) -> Option<(u64, u64)> {
    let n = t.nodes().find(is_gic)?;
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

/// Every enabled node with a compatible, but the root. A node's interrupt
/// parent is its interrupt-parent, else the nearest ancestor that is an
/// interrupt controller or names one; only interrupts whose parent is the
/// GIC (three cells) are kept.
pub fn devices(t: &Fdt) -> Vec<DtDevice> {
    let gic = t.nodes().find(is_gic);
    let gic_ph = gic.and_then(|n| n.prop("phandle")).and_then(|v| cell(v, 0));
    let gic_cells = gic.and_then(|n| n.prop("#interrupt-cells")).and_then(|v| cell(v, 0));
    // For each open node: its name, and whether its children's interrupts
    // go to the GIC.
    let mut names = [""; MAX_DEPTH];
    let mut to_gic = [false; MAX_DEPTH];
    let mut v = Vec::new();
    for n in t.nodes() {
        let d = n.depth;
        let named = n.prop("interrupt-parent").and_then(|p| cell(p, 0)).map(|p| gic_ph == Some(p));
        let own = named.unwrap_or(d > 0 && to_gic[d - 1]);
        to_gic[d] = if n.prop("#interrupt-cells").is_some() { is_gic(&n) } else { own };
        names[d] = n.name;
        let Some(c) = n.prop("compatible") else {
            continue;
        };
        if d == 0 || !enabled(&n) {
            continue;
        }
        let mut path = String::new();
        for s in &names[1..=d] {
            path.push('/');
            path.push_str(s);
        }
        let compatible = c.split(|&b| b == 0).filter_map(|s| core::str::from_utf8(s).ok()).filter(|s| !s.is_empty()).map(String::from).collect();
        let reg = n.reg().filter_map(|(a, len)| Some((t.translate(&n, a)?, len))).collect();
        let mut interrupts = Vec::new();
        if own && gic_cells == Some(3) {
            for s in n.prop("interrupts").unwrap_or(&[]).chunks_exact(12) {
                let (kind, num, flags) = (cell(s, 0), cell(s, 1), cell(s, 2));
                let intid = match (kind, num) {
                    (Some(0), Some(x)) => x.checked_add(32),
                    (Some(1), Some(x)) => x.checked_add(16),
                    _ => None,
                };
                if let (Some(intid), Some(f)) = (intid, flags) {
                    interrupts.push(DtIrq { intid, flags: f & 0xF });
                }
            }
        }
        let mac = n.prop("local-mac-address").and_then(|m| <[u8; 6]>::try_from(m).ok());
        v.push(DtDevice { path, compatible, reg, interrupts, mac });
    }
    v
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
        assert_eq!(ecam(&t), Some((0x40_1000_0000, 0x1000_0000, 0)));
        let d = devices(&t);
        let uart = d.iter().find(|d| d.path == "/pl011@9000000").unwrap();
        assert_eq!(uart.compatible, ["arm,pl011", "arm,primecell"]);
        assert_eq!(uart.reg, [(0x0900_0000, 0x1000)]);
        assert_eq!(uart.interrupts, [DtIrq { intid: 33, flags: 4 }]);
        // PPIs, and a node whose reg does not translate (/cpus has no
        // ranges).
        let timer = d.iter().find(|d| d.path == "/timer").unwrap();
        assert_eq!(timer.interrupts[2], DtIrq { intid: 27, flags: 4 });
        assert!(d.iter().find(|d| d.path == "/cpus/cpu@0").unwrap().reg.is_empty());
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
        assert_eq!(ecam(&t), None);
        let pcie = t.find_compatible("brcm,bcm2711-pcie").unwrap();
        assert_eq!(reg(&t, &pcie), Some((0xfd50_0000, 0x9310)));
        // Translated through /emmc2bus, the GIC named by the root's
        // interrupt-parent; disabled nodes are left out.
        let d = devices(&t);
        let mmc = d.iter().find(|d| d.path == "/emmc2bus/mmc@7e340000").unwrap();
        assert_eq!(mmc.reg, [(0xfe34_0000, 0x100)]);
        assert_eq!(mmc.interrupts, [DtIrq { intid: 158, flags: 4 }]);
        // GENET, behind /scb; the firmware adds its local-mac-address at
        // boot, which this file has none of.
        let eth = d.iter().find(|d| d.compatible.iter().any(|c| c == "brcm,bcm2711-genet-v5")).unwrap();
        assert_eq!(eth.reg, [(0xfd58_0000, 0x10000)]);
        assert_eq!(eth.mac, None);
        let aux = d.iter().find(|d| d.path == "/soc/serial@7e215040").unwrap();
        assert_eq!(aux.interrupts, [DtIrq { intid: 125, flags: 4 }]);
        let off = t.find_path("/soc/serial@7e201400").unwrap();
        assert_eq!(off.prop("status").and_then(str_prop), Some("disabled"));
        assert!(!d.iter().any(|d| d.path == "/soc/serial@7e201400"));
    }
}
