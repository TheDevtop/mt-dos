// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An SD host controller (SD Host Controller Simplified Specification),
//! polled, moving data through its buffer data port. Registers are only
//! touched 32 bits at a time, which both the BCM2711's EMMC2 and QEMU's
//! sdhci-pci take. One SDSC, SDHC or SDXC card, 3.3 V, 4-bit, Default
//! Speed (25 MHz): no voltage switch, no tuning.

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_IO, MTOS_ERR_TIMEOUT, MTOS_ERR_UNSUPPORTED, MtStatus};
use sdk_udrv::Mmio;

pub const SECTOR: usize = 512;
/// The most one command moves.
pub const CHUNK: usize = 64 * 1024;

// Registers; some words hold two or more of the specification's.
const BLOCK: usize = 0x04; // size, count 16 bits up
const ARG: usize = 0x08;
const CMD: usize = 0x0c; // transfer mode, command 16 bits up
const RESP: usize = 0x10;
const DATA: usize = 0x20;
const STATE: usize = 0x24;
const HOST: usize = 0x28; // host control, power control 8 bits up
const CLOCK: usize = 0x2c; // clock control, timeout 16 and reset 24 bits up
const INT: usize = 0x30;
const INT_ON: usize = 0x34;
const INT_SIGNAL: usize = 0x38;
const CAPS: usize = 0x40;
const VERSION: usize = 0xfc; // spec version 16 bits up

const INHIBIT: u32 = 3; // STATE: command and data lines busy

const CMD_DONE: u32 = 1 << 0;
const XFER_DONE: u32 = 1 << 1;
const WRITE_READY: u32 = 1 << 4;
const READ_READY: u32 = 1 << 5;
const ERROR: u32 = 1 << 15;
const CMD_TIMEOUT: u32 = 1 << 16;
// Those, and every error, show in INT; none interrupts.
const INTS: u32 = 0x03ff_0033;

const CLK_ON: u32 = 1 << 0;
const CLK_STABLE: u32 = 1 << 1;
const CLK_CARD: u32 = 1 << 2;
const TIMEOUT_MAX: u32 = 0xe << 16;
const RESET_ALL: u32 = 1 << 24;
const RESET_LINES: u32 = 3 << 25;

const WIDTH4: u32 = 1 << 1;
const POWER_33: u32 = 0xf << 8;

// Command flags: response type, CRC and index checks, data.
const R_NONE: u32 = 0;
const R2: u32 = 1 | 1 << 3;
const R1: u32 = 2 | 1 << 3 | 1 << 4;
const R1B: u32 = 3 | 1 << 3 | 1 << 4;
const R3: u32 = 2;
const WITH_DATA: u32 = 1 << 5;

// Transfer mode.
const T_COUNT: u32 = 1 << 1;
const T_ACMD12: u32 = 1 << 2;
const T_READ: u32 = 1 << 4;
const T_MULTI: u32 = 1 << 5;

const IDENT_HZ: u64 = 400_000;
const DEFAULT_HZ: u64 = 25_000_000;
// ms: a command or a block; a card coming out of reset.
const WAIT_MS: u64 = 1000;
const POWER_UP_MS: u64 = 1000;

pub struct Sd {
    m: Mmio,
    base_hz: u64,
    // SDHC and SDXC take sector numbers, SDSC byte offsets.
    high: bool,
    pub sectors: u64,
}

fn now_ms() -> u64 {
    // A clock that fails ends every wait at once.
    sdk_std::time().map_or(u64::MAX, |t| t.0 / 1_000_000)
}

impl Sd {
    /// Resets the controller at m and brings up the card in it. base_hz
    /// is the controller's base clock, 0 for what its capabilities say.
    pub fn open(m: Mmio, base_hz: u64) -> Result<Sd, MtStatus> {
        let mut sd = Sd { m, base_hz, high: false, sectors: 0 };
        sd.m.write32(CLOCK, RESET_ALL);
        sd.until(CLOCK, RESET_ALL, 0)?;
        if sd.base_hz == 0 {
            let mask = if sd.m.read32(VERSION) >> 16 & 0xff >= 2 { 0xff } else { 0x3f };
            sd.base_hz = (sd.m.read32(CAPS) >> 8 & mask) as u64 * 1_000_000;
        }
        if sd.base_hz == 0 {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        sd.m.write32(HOST, POWER_33);
        sd.m.write32(INT_ON, INTS);
        sd.m.write32(INT_SIGNAL, 0);
        sd.clock(IDENT_HZ)?;

        sd.cmd(0, 0, R_NONE, 0)?;
        // A card without CMD8 is SDSC version 1: it does not answer.
        let v2 = match sd.cmd(8, 0x1aa, R1, 0) {
            Ok(r) if r & 0xfff == 0x1aa => true,
            Ok(_) => return Err(MTOS_ERR_UNSUPPORTED),
            Err(MTOS_ERR_TIMEOUT) => false,
            Err(e) => return Err(e),
        };
        let end = now_ms() + POWER_UP_MS;
        let ocr = loop {
            sd.cmd(55, 0, R1, 0)?;
            let ocr = sd.cmd(41, 0x00ff_8000 | (v2 as u32) << 30, R3, 0)?;
            if ocr >> 31 != 0 {
                break ocr;
            }
            if now_ms() > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
        };
        sd.high = ocr >> 30 & 1 != 0;
        sd.cmd(2, 0, R2, 0)?;
        let rca = sd.cmd(3, 0, R1, 0)? & 0xffff_0000;
        sd.cmd(9, rca, R2, 0)?;
        sd.sectors = sectors(sd.csd())?;
        sd.cmd(7, rca, R1B, 0)?;
        sd.cmd(55, rca, R1, 0)?;
        sd.cmd(6, 2, R1, 0)?;
        sd.m.write32(HOST, sd.m.read32(HOST) | WIDTH4);
        if !sd.high {
            sd.cmd(16, SECTOR as u32, R1, 0)?;
        }
        sd.clock(DEFAULT_HZ)?;
        Ok(sd)
    }

    /// Reads out.len() / SECTOR sectors from sector on.
    pub fn read(&self, sector: u64, out: &mut [u8]) -> Result<(), MtStatus> {
        self.start(false, sector, out.len() / SECTOR)?;
        for s in out.chunks_mut(SECTOR) {
            self.wait(READ_READY)?;
            for w in s.chunks_mut(4) {
                w.copy_from_slice(&self.m.read32(DATA).to_le_bytes());
            }
        }
        self.wait(XFER_DONE)
    }

    /// Writes data, whole sectors, from sector on.
    pub fn write(&self, sector: u64, data: &[u8]) -> Result<(), MtStatus> {
        self.start(true, sector, data.len() / SECTOR)?;
        for s in data.chunks(SECTOR) {
            self.wait(WRITE_READY)?;
            for w in s.chunks(4) {
                self.m.write32(DATA, u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
            }
        }
        self.wait(XFER_DONE)
    }

    fn start(&self, write: bool, sector: u64, n: usize) -> Result<(), MtStatus> {
        if n == 0 || n * SECTOR > CHUNK {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let addr = if self.high { sector } else { sector * SECTOR as u64 };
        let addr = u32::try_from(addr).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        let (idx, mut mode) = match (write, n > 1) {
            (false, false) => (17, 0),
            (false, true) => (18, T_MULTI | T_COUNT | T_ACMD12),
            (true, false) => (24, 0),
            (true, true) => (25, T_MULTI | T_COUNT | T_ACMD12),
        };
        if !write {
            mode |= T_READ;
        }
        self.m.write32(BLOCK, (n as u32) << 16 | SECTOR as u32);
        self.cmd(idx, addr, R1 | WITH_DATA, mode).map(|_| ())
    }

    // Sends command idx and returns the first word of its response.
    fn cmd(&self, idx: u32, arg: u32, flags: u32, mode: u32) -> Result<u32, MtStatus> {
        self.until(STATE, INHIBIT, 0)?;
        self.m.write32(INT, !0);
        self.m.write32(ARG, arg);
        self.m.write32(CMD, (idx << 8 | flags) << 16 | mode);
        self.wait(CMD_DONE)?;
        Ok(self.m.read32(RESP))
    }

    // The CSD, as the controller keeps it: bits 127:8, CRC stripped.
    fn csd(&self) -> u128 {
        (0..4).fold(0, |v, i| v | (self.m.read32(RESP + 4 * i) as u128) << (32 * i))
    }

    // Waits for bit in INT and acknowledges it. An error resets the
    // command and data lines so the next command starts clean.
    fn wait(&self, bit: u32) -> Result<(), MtStatus> {
        let end = now_ms() + WAIT_MS;
        loop {
            let s = self.m.read32(INT);
            if s & ERROR != 0 {
                self.recover();
                return Err(if s & CMD_TIMEOUT != 0 { MTOS_ERR_TIMEOUT } else { MTOS_ERR_IO });
            }
            if s & bit != 0 {
                self.m.write32(INT, bit);
                return Ok(());
            }
            if now_ms() > end {
                self.recover();
                return Err(MTOS_ERR_TIMEOUT);
            }
        }
    }

    fn recover(&self) {
        self.m.write32(CLOCK, self.m.read32(CLOCK) & 0xffff | TIMEOUT_MAX | RESET_LINES);
        let _ = self.until(CLOCK, RESET_LINES, 0);
        self.m.write32(INT, !0);
    }

    // Waits for reg's mask bits to read want.
    fn until(&self, reg: usize, mask: u32, want: u32) -> Result<(), MtStatus> {
        let end = now_ms() + WAIT_MS;
        while self.m.read32(reg) & mask != want {
            if now_ms() > end {
                return Err(MTOS_ERR_TIMEOUT);
            }
        }
        Ok(())
    }

    // The card clock at most hz: the base clock divided by twice a power
    // of two, which version 2 controllers need and 3 take.
    fn clock(&self, hz: u64) -> Result<(), MtStatus> {
        self.m.write32(CLOCK, TIMEOUT_MAX);
        let mut n = 0;
        while self.base_hz / (2 * n).max(1) > hz {
            n = (2 * n).max(1);
        }
        if n > 0x3ff {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        let c = TIMEOUT_MAX | (n as u32 & 0xff) << 8 | (n as u32 >> 8) << 6 | CLK_ON;
        self.m.write32(CLOCK, c);
        self.until(CLOCK, CLK_STABLE, CLK_STABLE)?;
        self.m.write32(CLOCK, c | CLK_CARD);
        Ok(())
    }
}

// The card's size in sectors from its CSD; csd >> (b - 8) is CSD bit b.
fn sectors(csd: u128) -> Result<u64, MtStatus> {
    let bits = |lo: u32, n: u32| (csd >> (lo - 8)) as u64 & ((1 << n) - 1);
    match bits(126, 2) {
        0 => {
            let (len, size, mult) = (bits(80, 4), bits(62, 12), bits(47, 3));
            let shift = (mult + 2 + len).checked_sub(9).ok_or(MTOS_ERR_UNSUPPORTED)?;
            Ok((size + 1) << shift)
        }
        1 => Ok((bits(48, 22) + 1) * 1024),
        _ => Err(MTOS_ERR_UNSUPPORTED),
    }
}
