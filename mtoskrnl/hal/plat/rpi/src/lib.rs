// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Raspberry Pi 4 / 400 (BCM2711): the VideoCore mailbox, the PCIe root
//! complex as the UEFI firmware left it, DMA limits, PSCI and the Mini
//! UART console. The GIC-400
//! and the generic timer are mtoskrnl-hal-cpu-aarch64's.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use mtoskrnl_hal_fw_dt::{self as dt, Fdt};

#[cfg(target_arch = "aarch64")]
mod rpi;

#[cfg(target_arch = "aarch64")]
pub use rpi::{MiniUart, Rpi};

/// What the platform needs from the device tree, read before boot memory
/// is reclaimed. Addresses are CPU physical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub mbox: u64,
    /// The VideoCore sees RAM [vc_phys, vc_phys + vc_size) at vc_bus.
    pub vc_bus: u64,
    pub vc_phys: u64,
    pub vc_size: u64,
    pub pcie: u64,
    pub pcie_size: u64,
    /// PCI memory [mem_bus, mem_bus + mem_size) shows at mem_phys (the
    /// outbound window).
    pub mem_bus: u64,
    pub mem_phys: u64,
    pub mem_size: u64,
    /// PCIe devices reach RAM below this (the inbound window, 3 GiB).
    pub dma_end: u64,
}

/// The BCM2711's devices, if t describes one.
pub fn probe(t: &Fdt) -> Option<Config> {
    if !t.find_path("/")?.is_compatible("brcm,bcm2711") {
        return None;
    }
    let (mbox, _) = dt::reg(t, &t.find_compatible("brcm,bcm2835-mbox")?)?;
    let (vc_bus, vc_phys, vc_size) = t.find_path("/soc")?.dma_ranges().next()?;
    let pcie = t.find_compatible("brcm,bcm2711-pcie")?;
    let (pcie_phys, pcie_size) = dt::reg(t, &pcie)?;
    let (mem_bus, mem_scb, mem_size) = pcie.ranges().next()?;
    let mem_phys = t.translate(&pcie, mem_scb)?;
    // PCI addresses map 1:1 onto /scb's, and /scb's onto the CPU's.
    let (_, dma_phys, dma_size) = pcie.dma_ranges().next()?;
    Some(Config {
        mbox,
        vc_bus,
        vc_phys,
        vc_size,
        pcie: pcie_phys,
        pcie_size,
        mem_bus,
        mem_phys,
        mem_size,
        dma_end: dma_phys.checked_add(dma_size)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpi_400() {
        let t = dt::parse(include_bytes!("../../../fw/dt/testdata/bcm2711-rpi-400.dtb"));
        let c = probe(&t.unwrap()).unwrap();
        assert_eq!(
            c,
            Config {
                mbox: 0xfe00_b880,
                vc_bus: 0xc000_0000,
                vc_phys: 0,
                vc_size: 0x4000_0000,
                pcie: 0xfd50_0000,
                pcie_size: 0x9310,
                mem_bus: 0xc000_0000,
                mem_phys: 0x6_0000_0000,
                mem_size: 0x4000_0000,
                dma_end: 0xc000_0000,
            }
        );
    }

    #[test]
    fn qemu_virt() {
        let t = dt::parse(include_bytes!("../../../fw/dt/testdata/qemu-virt.dtb"));
        assert_eq!(probe(&t.unwrap()), None);
    }
}
