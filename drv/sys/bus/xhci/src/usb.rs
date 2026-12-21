// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Enumeration, once, from the root ports down through hubs: each device
//! is addressed, its descriptors read, and its first configuration set
//! with the bulk and interrupt endpoints of its interfaces' first
//! alternate settings.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_TIMEOUT, MtStatus};

use crate::xhci::{At, EpDesc, FULL, HIGH, LOW, SUPER, Xhci};

const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const GET_DESCRIPTOR: u8 = 6;
const SET_CONFIGURATION: u8 = 9;
const SET_HUB_DEPTH: u8 = 12;
// Hub port features.
const PORT_RESET: u16 = 4;
const PORT_POWER: u16 = 8;
const C_PORT_CONNECTION: u16 = 16;
const C_PORT_RESET: u16 = 20;
// wPortStatus and wPortChange bits.
const CONNECTION: u16 = 1;
const ENABLE: u16 = 1 << 1;
const LOW_SPEED: u16 = 1 << 9;
const HIGH_SPEED: u16 = 1 << 10;
const RESET_CHANGE: u16 = 1 << 4;

const HUB: u8 = 9;
// A route string has room for five tiers of hubs.
const TIERS: u8 = 5;

const SPEEDS: [&str; 6] = ["?", "full", "low", "high", "super", "super+"];

fn setup(ty: u8, req: u8, value: u16, index: u16, len: u16) -> [u8; 8] {
    let (v, i, l) = (value.to_le_bytes(), index.to_le_bytes(), len.to_le_bytes());
    [ty, req, v[0], v[1], i[0], i[1], l[0], l[1]]
}

// Root port, then the hub ports down to the device: 1.3.2.
fn path(at: &At) -> String {
    let mut s = format!("{}", at.port);
    for i in 0..at.depth {
        let _ = write!(s, ".{}", at.route >> (4 * i) & 0xF);
    }
    s
}

/// Brings up every device on x; one that fails is logged and left out.
pub fn enumerate(x: &mut Xhci) {
    for p in 1..=x.ports() {
        match x.reset_port(p) {
            Ok(Some(speed)) => attach(x, At { port: p, route: 0, depth: 0, speed, tt: (0, 0) }),
            Ok(None) => {}
            Err(e) => x.host().log(&format!("usb0: port {p}: error {e}")),
        }
    }
}

fn attach(x: &mut Xhci, at: At) {
    let r = x.address(at).and_then(|slot| match configure(x, slot, &at) {
        Ok(hub) => Ok((slot, hub)),
        Err(e) => {
            x.forget(slot);
            Err(e)
        }
    });
    match r {
        Ok((slot, Some((n, pwr)))) => ports(x, slot, &at, n, pwr),
        Ok(_) => {}
        Err(e) => x.host().log(&format!("usb0: port {}: error {e}", path(&at))),
    }
}

// Reads slot's descriptors and sets its first configuration. A hub gives
// back its port count and power-on time (2 ms units).
fn configure(x: &mut Xhci, slot: u8, at: &At) -> Result<Option<(u8, u8)>, MtStatus> {
    let mut d = vec![0u8; 18];
    if x.control(slot, setup(0x80, GET_DESCRIPTOR, 0x0100, 0, 18), &mut d)? < 18 {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let mut c = [0u8; 9];
    if x.control(slot, setup(0x80, GET_DESCRIPTOR, 0x0200, 0, 9), &mut c)? < 9 {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    let total = u16::from_le_bytes([c[2], c[3]]).max(9);
    let mut cfg = vec![0u8; total as usize];
    let n = x.control(slot, setup(0x80, GET_DESCRIPTOR, 0x0200, 0, total), &mut cfg)?;
    cfg.truncate(n);

    let hub = match d[4] {
        HUB => Some(hub_desc(x, slot, at)?),
        _ => None,
    };
    x.configure(slot, &endpoints(&cfg), hub.map(|h| (h.0, h.1)))?;
    x.control(slot, setup(0, SET_CONFIGURATION, c[5] as u16, 0, 0), &mut [])?;
    x.host().log(&format!(
        "usb0: {slot}: {:02x}{:02x}:{:02x}{:02x} port {} {}",
        d[9],
        d[8],
        d[11],
        d[10],
        path(at),
        SPEEDS.get(at.speed as usize).unwrap_or(&"?")
    ));
    d.extend_from_slice(&cfg);
    if let Some(dev) = x.devs.iter_mut().find(|v| v.slot == slot) {
        dev.desc = d;
    }
    Ok(hub.map(|h| (h.0, h.2)))
}

// A hub's port count, TT think time and power-on time.
fn hub_desc(x: &mut Xhci, slot: u8, at: &At) -> Result<(u8, u8, u8), MtStatus> {
    let ty = if at.speed >= SUPER { 0x2A } else { 0x29 };
    let mut h = [0u8; 12];
    if x.control(slot, setup(0xA0, GET_DESCRIPTOR, ty << 8, 0, 12), &mut h)? < 7 {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    Ok((h[2], h[3] >> 5 & 3, h[5]))
}

// The bulk and interrupt endpoints of each interface's first alternate
// setting.
fn endpoints(cfg: &[u8]) -> Vec<EpDesc> {
    let mut v: Vec<EpDesc> = Vec::new();
    let (mut at, mut alt0) = (0, false);
    while at + 2 <= cfg.len() {
        let len = cfg[at] as usize;
        if len < 2 || at + len > cfg.len() {
            break;
        }
        let b = &cfg[at..at + len];
        match b[1] {
            4 if len >= 9 => alt0 = b[3] == 0,
            5 if len >= 7 && alt0 => {
                let mps = u16::from_le_bytes([b[4], b[5]]);
                v.push(EpDesc { addr: b[2], attrs: b[3], mps, interval: b[6], burst: 0 });
            }
            // The SuperSpeed companion follows its endpoint.
            0x30 if len >= 6 && alt0 => {
                if let Some(e) = v.last_mut() {
                    e.burst = b[2];
                }
            }
            _ => {}
        }
        at += len;
    }
    v
}

// Powers hub slot's n ports and attaches what is on them.
fn ports(x: &mut Xhci, slot: u8, at: &At, n: u8, pwr: u8) {
    if at.depth >= TIERS {
        return;
    }
    if at.speed >= SUPER && x.control(slot, setup(0x20, SET_HUB_DEPTH, at.depth as u16, 0, 0), &mut []).is_err() {
        x.host().log(&format!("usb0: hub {}: no depth", path(at)));
        return;
    }
    for p in 1..=n {
        let _ = x.control(slot, setup(0x23, SET_FEATURE, PORT_POWER, p as u16, 0), &mut []);
    }
    // Power good, then the 100 ms a connect takes to settle.
    x.host().sleep_ms(2 * pwr as u32 + 100);
    for p in 1..=n {
        match port(x, slot, at, p) {
            Ok(Some(child)) => attach(x, child),
            Ok(None) => {}
            Err(e) => x.host().log(&format!("usb0: hub {} port {p}: error {e}", path(at))),
        }
    }
}

fn port_status(x: &mut Xhci, slot: u8, p: u8) -> Result<(u16, u16), MtStatus> {
    let mut b = [0u8; 4];
    if x.control(slot, setup(0xA3, GET_STATUS, 0, p as u16, 4), &mut b)? < 4 {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    Ok((u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
}

// Resets port p of hub slot if a device is there, and returns where that
// device is once the port is enabled.
fn port(x: &mut Xhci, slot: u8, at: &At, p: u8) -> Result<Option<At>, MtStatus> {
    if port_status(x, slot, p)?.0 & CONNECTION == 0 {
        return Ok(None);
    }
    x.control(slot, setup(0x23, SET_FEATURE, PORT_RESET, p as u16, 0), &mut [])?;
    let end = x.host().time().0 + 500_000_000;
    let st = loop {
        x.host().sleep_ms(10);
        let (st, ch) = port_status(x, slot, p)?;
        if ch & RESET_CHANGE != 0 {
            break st;
        }
        if x.host().time().0 > end {
            return Err(MTOS_ERR_TIMEOUT);
        }
    };
    x.control(slot, setup(0x23, CLEAR_FEATURE, C_PORT_RESET, p as u16, 0), &mut [])?;
    x.control(slot, setup(0x23, CLEAR_FEATURE, C_PORT_CONNECTION, p as u16, 0), &mut [])?;
    if st & ENABLE == 0 {
        return Ok(None);
    }
    let speed = match () {
        _ if at.speed >= SUPER => SUPER,
        _ if st & LOW_SPEED != 0 => LOW,
        _ if st & HIGH_SPEED != 0 => HIGH,
        _ => FULL,
    };
    // Low and full speed below a high-speed hub go through its TT.
    let tt = match (speed, at.speed) {
        (LOW | FULL, HIGH) => (slot, p),
        _ => at.tt,
    };
    x.host().sleep_ms(10);
    let route = at.route | (p.min(15) as u32) << (4 * at.depth);
    Ok(Some(At { port: at.port, route, depth: at.depth + 1, speed, tt }))
}
