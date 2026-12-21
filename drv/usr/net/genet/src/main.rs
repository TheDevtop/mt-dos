// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! udrv-genet.exe: the Raspberry Pi 4's GENET v5 Ethernet MAC and its
//! RGMII PHY, as \srv\<srv> (ether0) through sdk_udrv::ether. Polled, on
//! DMA ring 16 alone: 256 receive buffers the MAC fills in turn, and one
//! transmit buffer, each frame waited for. The link is brought up by
//! autonegotiation over MDIO and checked while it is down; frames sent
//! then are dropped. sm.exe gives it the "brcm,bcm2711-genet-v5" device
//! and its mac=; cfg phy=<addr> names the PHY (1 on the Pi 4).

#![no_std]
#![no_main]
#![forbid(unsafe_code)]

extern crate alloc;

use base_abi::{
    MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_NOT_FOUND, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MtStatus,
};
use sdk_std::{eprintln, println};
use sdk_udrv::ether::{self, MTU, Nic};
use sdk_udrv::{Device, Dma, Mmio};

sdk_std::exe!(main);

// System, RGMII, receive buffer and UniMAC registers.
const SYS_REV_CTRL: usize = 0x00;
const SYS_PORT_CTRL: usize = 0x04;
const SYS_RBUF_FLUSH_CTRL: usize = 0x08;
const EXT_RGMII_OOB_CTRL: usize = 0x8c;
const RBUF_CTRL: usize = 0x300;
const RBUF_TBUF_SIZE_CTRL: usize = 0x3b4;
const UMAC_CMD: usize = 0x808;
const UMAC_MAC0: usize = 0x80c;
const UMAC_MAC1: usize = 0x810;
const UMAC_MAX_FRAME_LEN: usize = 0x814;
const UMAC_TX_FLUSH: usize = 0xb34;
const UMAC_MIB_CTRL: usize = 0xd80;
const MDIO_CMD: usize = 0xe14;

const PORT_MODE_EXT_GPHY: u32 = 3;
const RGMII_LINK: u32 = 1 << 4;
const OOB_DISABLE: u32 = 1 << 5;
const RGMII_MODE_EN: u32 = 1 << 6;
// The Pi 4's PHY adds the receive delay itself (rgmii-rxid).
const ID_MODE_DIS: u32 = 1 << 16;
const RBUF_ALIGN_2B: u32 = 1 << 1;
const CMD_TX_EN: u32 = 1 << 0;
const CMD_RX_EN: u32 = 1 << 1;
const CMD_SPEED_SHIFT: u32 = 2;
const CMD_SW_RESET: u32 = 1 << 13;
const CMD_LCL_LOOP_EN: u32 = 1 << 15;
const MIB_RESET: u32 = 7;
const MDIO_START_BUSY: u32 = 1 << 29;
const MDIO_READ_FAIL: u32 = 1 << 28;
const MDIO_RD: u32 = 2 << 26;
const MDIO_WR: u32 = 1 << 26;
// Body, header, VLAN tag, Broadcom tag, FCS and pad.
const MAX_FRAME: u32 = 1536;

// DMA: 256 descriptors of 12 bytes per direction in the MAC, then each
// direction's ring registers, of which ring 16 is the default queue's.
const DESCS: usize = 256;
const DESC: usize = 12;
const RX_DESC: usize = 0x2000;
const TX_DESC: usize = 0x4000;
const RDMA: usize = RX_DESC + DESCS * DESC;
const TDMA: usize = TX_DESC + DESCS * DESC;
const Q: usize = 16;
const RING: usize = 0x40;
const RX_RING: usize = RDMA + Q * RING;
const TX_RING: usize = TDMA + Q * RING;
const RX_REGS: usize = RDMA + (Q + 1) * RING;
const TX_REGS: usize = TDMA + (Q + 1) * RING;
// Per ring.
const RDMA_WRITE_PTR: usize = 0x00;
const RDMA_PROD_INDEX: usize = 0x08;
const RDMA_CONS_INDEX: usize = 0x0c;
const TDMA_READ_PTR: usize = 0x00;
const TDMA_CONS_INDEX: usize = 0x08;
const TDMA_PROD_INDEX: usize = 0x0c;
const DMA_RING_BUF_SIZE: usize = 0x10;
const DMA_START_ADDR: usize = 0x14;
const DMA_END_ADDR: usize = 0x1c;
const DMA_MBUF_DONE_THRESH: usize = 0x24;
const TDMA_FLOW_PERIOD: usize = 0x28;
const RDMA_XON_XOFF_THRESH: usize = 0x28;
const RDMA_READ_PTR: usize = 0x2c;
const TDMA_WRITE_PTR: usize = 0x2c;
// Per direction.
const DMA_RING_CFG: usize = 0x00;
const DMA_CTRL: usize = 0x04;
const DMA_SCB_BURST_SIZE: usize = 0x0c;
const DMA_EN: u32 = 1;
const DMA_BURST: u32 = 8;
const DMA_FC_THRESH: u32 = 5 << 16 | (DESCS as u32 >> 4);
// Descriptor words.
const D_LEN_STATUS: usize = 0;
const D_ADDR_LO: usize = 4;
const D_ADDR_HI: usize = 8;
const D_OWN: u32 = 0x8000;
const D_EOP: u32 = 0x4000;
const D_SOP: u32 = 0x2000;
const D_TX_APPEND_CRC: u32 = 0x40;
const D_TX_QTAG: u32 = 0x3F << 7;

const BUF: usize = 2048;
// The MAC puts 2 bytes before each frame so its IP header is aligned.
const RX_PAD: usize = 2;

// MII registers and bits.
const BMCR: u32 = 0;
const BMSR: u32 = 1;
const ADVERTISE: u32 = 4;
const LPA: u32 = 5;
const CTRL1000: u32 = 9;
const STAT1000: u32 = 10;
const BMCR_ANENABLE: u16 = 1 << 12;
const BMCR_ANRESTART: u16 = 1 << 9;
const BMSR_LSTATUS: u16 = 1 << 2;
const BMSR_ANEGCOMPLETE: u16 = 1 << 5;
const LPA_100: u16 = 0x0180;
const ADV_1000FULL: u16 = 1 << 9;
const LPA_1000FULL: u16 = 1 << 11;

// ms: how long a read waits for a frame, a send for the MAC, an MDIO
// access for the PHY, and how often a link that is down is looked at.
const RECV_MS: u64 = 10;
const SEND_MS: u64 = 100;
const MDIO_MS: u64 = 20;
const LINK_MS: u64 = 500;

struct Genet {
    m: Mmio,
    mac: [u8; 6],
    phy: u32,
    rx: Dma,
    tx: Dma,
    // Our copy of the receive consumer index and the next descriptors.
    c_index: u32,
    rx_index: usize,
    tx_index: usize,
    link: bool,
    // When the link is next looked at while down.
    look: u64,
}

fn now_ms() -> u64 {
    sdk_std::time().map_or(0, |t| t.0 / 1_000_000)
}

fn parse_mac(s: &str) -> Option<[u8; 6]> {
    if s.len() != 12 {
        return None;
    }
    let mut m = [0u8; 6];
    for (i, x) in m.iter_mut().enumerate() {
        *x = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(m)
}

impl Genet {
    fn open(dev: &Device) -> Result<Genet, MtStatus> {
        let (mut mac, mut phy) = (None, 1);
        for c in &dev.cfg {
            match c.split_once('=') {
                Some(("mac", v)) => mac = Some(parse_mac(v).ok_or(MTOS_ERR_INVALID_ARG)?),
                Some(("phy", v)) => phy = v.parse().ok().filter(|&p| p < 32).ok_or(MTOS_ERR_INVALID_ARG)?,
                _ => return Err(MTOS_ERR_INVALID_ARG),
            }
        }
        let mac = mac.ok_or(MTOS_ERR_INVALID_ARG)?;
        let &(pa, len) = dev.reg.first().ok_or(MTOS_ERR_NOT_FOUND)?;
        let m = Mmio::map(pa, len as usize)?;
        // GENET v5 reports itself as major 6.
        if m.read32(SYS_REV_CTRL) >> 24 & 0xF != 6 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let rx = Dma::alloc(DESCS * BUF, u32::MAX as u64)?;
        let tx = Dma::alloc(BUF, u32::MAX as u64)?;
        let mut g = Genet { m, mac, phy, rx, tx, c_index: 0, rx_index: 0, tx_index: 0, link: false, look: 0 };
        g.m.write32(SYS_PORT_CTRL, PORT_MODE_EXT_GPHY);
        g.reset();
        g.m.write32(UMAC_MAC0, u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]));
        g.m.write32(UMAC_MAC1, u32::from(mac[4]) << 8 | u32::from(mac[5]));
        g.dma_off();
        g.rx_init()?;
        g.tx_init();
        g.dma_on();
        let bmcr = g.mdio_read(BMCR)?;
        g.mdio_write(BMCR, bmcr | BMCR_ANENABLE | BMCR_ANRESTART)?;
        Ok(g)
    }

    fn reset(&self) {
        let r = self.m.read32(SYS_RBUF_FLUSH_CTRL);
        self.m.write32(SYS_RBUF_FLUSH_CTRL, r | 2);
        self.m.write32(SYS_RBUF_FLUSH_CTRL, r & !2);
        self.m.write32(SYS_RBUF_FLUSH_CTRL, 0);
        self.m.write32(UMAC_CMD, 0);
        self.m.write32(UMAC_CMD, CMD_SW_RESET | CMD_LCL_LOOP_EN);
        sdk_std::sleep(1_000_000);
        self.m.write32(UMAC_CMD, 0);
        self.m.write32(UMAC_MIB_CTRL, MIB_RESET);
        self.m.write32(UMAC_MIB_CTRL, 0);
        self.m.write32(UMAC_MAX_FRAME_LEN, MAX_FRAME);
        self.m.write32(RBUF_CTRL, self.m.read32(RBUF_CTRL) | RBUF_ALIGN_2B);
        self.m.write32(RBUF_TBUF_SIZE_CTRL, 1);
    }

    fn dma_off(&self) {
        for regs in [TX_REGS, RX_REGS] {
            self.m.write32(regs + DMA_CTRL, self.m.read32(regs + DMA_CTRL) & !DMA_EN);
        }
        self.m.write32(UMAC_TX_FLUSH, 1);
        sdk_std::sleep(1_000_000);
        self.m.write32(UMAC_TX_FLUSH, 0);
    }

    fn dma_on(&self) {
        let ctrl = 1 << (Q + 1) | DMA_EN;
        self.m.write32(TX_REGS + DMA_CTRL, ctrl);
        self.m.write32(RX_REGS + DMA_CTRL, self.m.read32(RX_REGS + DMA_CTRL) | ctrl);
    }

    fn rx_init(&mut self) -> Result<(), MtStatus> {
        self.m.write32(RX_REGS + DMA_SCB_BURST_SIZE, DMA_BURST);
        self.m.write32(RX_RING + DMA_START_ADDR, 0);
        self.m.write32(RX_RING + RDMA_READ_PTR, 0);
        self.m.write32(RX_RING + RDMA_WRITE_PTR, 0);
        self.m.write32(RX_RING + DMA_END_ADDR, (DESCS * DESC / 4 - 1) as u32);
        // The producer index cannot be set: the consumer follows it.
        self.c_index = self.m.read32(RX_RING + RDMA_PROD_INDEX) & 0xFFFF;
        self.m.write32(RX_RING + RDMA_CONS_INDEX, self.c_index);
        self.rx_index = self.c_index as usize % DESCS;
        self.m.write32(RX_RING + DMA_RING_BUF_SIZE, (DESCS as u32) << 16 | BUF as u32);
        self.m.write32(RX_RING + RDMA_XON_XOFF_THRESH, DMA_FC_THRESH);
        self.m.write32(RX_REGS + DMA_RING_CFG, 1 << Q);
        // No dirty line of ours may land on what the MAC writes.
        self.rx.sync_to_device(0, DESCS * BUF)?;
        for i in 0..DESCS {
            let pa = self.rx.phys() + (i * BUF) as u64;
            let d = RX_DESC + i * DESC;
            self.m.write32(d + D_ADDR_LO, pa as u32);
            self.m.write32(d + D_ADDR_HI, (pa >> 32) as u32);
            self.m.write32(d + D_LEN_STATUS, (BUF as u32) << 16 | D_OWN);
        }
        Ok(())
    }

    fn tx_init(&mut self) {
        self.m.write32(TX_REGS + DMA_SCB_BURST_SIZE, DMA_BURST);
        self.m.write32(TX_RING + DMA_START_ADDR, 0);
        self.m.write32(TX_RING + TDMA_READ_PTR, 0);
        self.m.write32(TX_RING + TDMA_WRITE_PTR, 0);
        self.m.write32(TX_RING + DMA_END_ADDR, (DESCS * DESC / 4 - 1) as u32);
        // The consumer index cannot be set: the producer follows it.
        let c = self.m.read32(TX_RING + TDMA_CONS_INDEX) & 0xFFFF;
        self.m.write32(TX_RING + TDMA_PROD_INDEX, c);
        self.tx_index = c as usize % DESCS;
        self.m.write32(TX_RING + DMA_MBUF_DONE_THRESH, 1);
        self.m.write32(TX_RING + TDMA_FLOW_PERIOD, 0);
        self.m.write32(TX_RING + DMA_RING_BUF_SIZE, (DESCS as u32) << 16 | BUF as u32);
        self.m.write32(TX_REGS + DMA_RING_CFG, 1 << Q);
    }

    fn mdio(&self, cmd: u32) -> Result<u32, MtStatus> {
        self.m.write32(MDIO_CMD, cmd);
        self.m.write32(MDIO_CMD, cmd | MDIO_START_BUSY);
        let end = now_ms() + MDIO_MS;
        loop {
            let r = self.m.read32(MDIO_CMD);
            if r & MDIO_START_BUSY == 0 {
                return Ok(r);
            }
            if now_ms() > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
        }
    }

    fn mdio_read(&self, reg: u32) -> Result<u16, MtStatus> {
        let r = self.mdio(MDIO_RD | self.phy << 21 | reg << 16)?;
        if r & MDIO_READ_FAIL != 0 {
            return Err(MTOS_ERR_IO);
        }
        Ok(r as u16)
    }

    fn mdio_write(&self, reg: u32, v: u16) -> Result<(), MtStatus> {
        self.mdio(MDIO_WR | self.phy << 21 | reg << 16 | u32::from(v)).map(|_| ())
    }

    // Brings the MAC up once the PHY has a link, at the speed it agreed.
    fn check_link(&mut self) -> Result<(), MtStatus> {
        if self.link || now_ms() < self.look {
            return Ok(());
        }
        self.look = now_ms() + LINK_MS;
        // The link bit latches low: the second read is now.
        self.mdio_read(BMSR)?;
        let bmsr = self.mdio_read(BMSR)?;
        if bmsr & BMSR_LSTATUS == 0 || bmsr & BMSR_ANEGCOMPLETE == 0 {
            return Ok(());
        }
        let gig = self.mdio_read(CTRL1000)? & ADV_1000FULL != 0 && self.mdio_read(STAT1000)? & LPA_1000FULL != 0;
        let speed = match (gig, self.mdio_read(ADVERTISE)? & self.mdio_read(LPA)? & LPA_100 != 0) {
            (true, _) => 2,
            (false, true) => 1,
            (false, false) => 0,
        };
        let oob = self.m.read32(EXT_RGMII_OOB_CTRL) & !OOB_DISABLE | RGMII_LINK | RGMII_MODE_EN | ID_MODE_DIS;
        self.m.write32(EXT_RGMII_OOB_CTRL, oob);
        self.m.write32(UMAC_CMD, speed << CMD_SPEED_SHIFT);
        self.m.write32(UMAC_CMD, speed << CMD_SPEED_SHIFT | CMD_TX_EN | CMD_RX_EN);
        self.link = true;
        println!("udrv-genet: link up, {} Mb/s", [10, 100, 1000][speed as usize]);
        Ok(())
    }
}

impl Nic for Genet {
    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn recv(&mut self, out: &mut [u8]) -> Result<usize, MtStatus> {
        let end = now_ms() + RECV_MS;
        loop {
            self.check_link()?;
            if self.link && self.m.read32(RX_RING + RDMA_PROD_INDEX) & 0xFFFF != self.c_index {
                let d = RX_DESC + self.rx_index * DESC;
                let len = (self.m.read32(d + D_LEN_STATUS) >> 16 & 0xFFF) as usize;
                let at = self.rx_index * BUF;
                self.rx.sync_from_device(at, BUF)?;
                let n = len.saturating_sub(RX_PAD).min(out.len()).min(MTU);
                self.rx.read(at + RX_PAD, &mut out[..n]);
                self.c_index = (self.c_index + 1) & 0xFFFF;
                self.m.write32(RX_RING + RDMA_CONS_INDEX, self.c_index);
                self.rx_index = (self.rx_index + 1) % DESCS;
                return Ok(n);
            }
            if now_ms() >= end {
                return Err(MTOS_ERR_TIMEOUT);
            }
            sdk_std::sleep(1_000_000);
        }
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), MtStatus> {
        if !self.link {
            return Ok(());
        }
        self.tx.write(0, frame);
        self.tx.sync_to_device(0, frame.len())?;
        let pa = self.tx.phys();
        let d = TX_DESC + self.tx_index * DESC;
        self.m.write32(d + D_ADDR_LO, pa as u32);
        self.m.write32(d + D_ADDR_HI, (pa >> 32) as u32);
        self.m.write32(d + D_LEN_STATUS, (frame.len() as u32) << 16 | D_TX_QTAG | D_TX_APPEND_CRC | D_SOP | D_EOP);
        self.tx_index = (self.tx_index + 1) % DESCS;
        let prod = (self.m.read32(TX_RING + TDMA_PROD_INDEX) + 1) & 0xFFFF;
        self.m.write32(TX_RING + TDMA_PROD_INDEX, prod);
        let end = now_ms() + SEND_MS;
        while self.m.read32(TX_RING + TDMA_CONS_INDEX) & 0xFFFF != prod {
            if now_ms() > end {
                return Err(MTOS_ERR_IO);
            }
        }
        Ok(())
    }
}

fn main() -> i32 {
    let dev = match Device::from_args() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("udrv-genet: bad arguments: error {e}");
            return 1;
        }
    };
    let mut g = match Genet::open(&dev) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("udrv-genet: {}: error {e}", dev.srv);
            return 1;
        }
    };
    let m = g.mac;
    println!("udrv-genet: {}: {:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", dev.srv, m[0], m[1], m[2], m[3], m[4], m[5]);
    match ether::serve(&dev.srv, &mut g) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("udrv-genet: {}: error {e}", dev.srv);
            1
        }
    }
}
