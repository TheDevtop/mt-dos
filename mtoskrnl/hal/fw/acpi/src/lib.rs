// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ACPI: RSDP -> XSDT/RSDT -> MADT, for I/O APICs and the interrupt source
//! overrides that say where ISA IRQs really arrive.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]

use base_abi::{MTOS_ERR_BAD_FORMAT, MTOS_ERR_NOT_FOUND, MtStatus};
use mtoskrnl_hal_core::IrqRoute;

pub const MAX_IOAPICS: usize = 8;
const HDR_LEN: usize = 36;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IoApic {
    pub id: u8,
    pub addr: u32,
    pub gsi_base: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Madt {
    pub lapic_addr: u32,
    pub ioapics: [IoApic; MAX_IOAPICS],
    pub nioapic: usize,
    iso: [Option<IrqRoute>; 16],
}

impl Madt {
    /// ISA IRQs are edge-triggered, active-high and identity-mapped unless
    /// an override says otherwise.
    pub fn isa_irq_route(&self, irq: u8) -> Option<IrqRoute> {
        let i = irq as usize;
        if i >= 16 {
            return None;
        }
        Some(self.iso[i].unwrap_or(IrqRoute { gsi: irq as u32, active_low: false, level: false }))
    }
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

fn sum_ok(b: &[u8]) -> bool {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) == 0
}

/// Checks a full SDT (header + body) and returns it trimmed to its length.
fn sdt<'a>(b: &'a [u8], sig: &[u8; 4]) -> Result<&'a [u8], MtStatus> {
    let len = u32_at(b, 4).ok_or(MTOS_ERR_BAD_FORMAT)? as usize;
    let t = b.get(..len).ok_or(MTOS_ERR_BAD_FORMAT)?;
    if len < HDR_LEN || &t[..4] != sig || !sum_ok(t) {
        return Err(MTOS_ERR_BAD_FORMAT);
    }
    Ok(t)
}

pub fn parse_madt(b: &[u8]) -> Result<Madt, MtStatus> {
    let t = sdt(b, b"APIC")?;
    let mut m = Madt {
        lapic_addr: u32_at(t, HDR_LEN).ok_or(MTOS_ERR_BAD_FORMAT)?,
        ioapics: [IoApic::default(); MAX_IOAPICS],
        nioapic: 0,
        iso: [None; 16],
    };
    let mut o = HDR_LEN + 8;
    while o < t.len() {
        let kind = t[o];
        let len = *t.get(o + 1).ok_or(MTOS_ERR_BAD_FORMAT)? as usize;
        let e = t.get(o..o.checked_add(len).ok_or(MTOS_ERR_BAD_FORMAT)?).ok_or(MTOS_ERR_BAD_FORMAT)?;
        if len < 2 {
            return Err(MTOS_ERR_BAD_FORMAT);
        }
        match kind {
            1 if len >= 12 && m.nioapic < MAX_IOAPICS => {
                m.ioapics[m.nioapic] = IoApic { id: e[2], addr: u32_at(e, 4).unwrap_or(0), gsi_base: u32_at(e, 8).unwrap_or(0) };
                m.nioapic += 1;
            }
            2 if len >= 10 && e[2] == 0 && e[3] < 16 => {
                let flags = u16_at(e, 8).unwrap_or(0);
                m.iso[e[3] as usize] = Some(IrqRoute {
                    gsi: u32_at(e, 4).unwrap_or(0),
                    active_low: flags & 3 == 3,
                    level: flags >> 2 & 3 == 3,
                });
            }
            _ => {}
        }
        o += len;
    }
    Ok(m)
}

/// Finds and parses the MADT. read(phys, len) returns len bytes of physical
/// memory, or None if they are not accessible.
pub fn find_madt<'a>(rsdp_phys: u64, read: &dyn Fn(u64, usize) -> Option<&'a [u8]>) -> Result<Madt, MtStatus> {
    let bad = MTOS_ERR_BAD_FORMAT;
    let r = read(rsdp_phys, 20).ok_or(bad)?;
    if &r[..8] != b"RSD PTR " || !sum_ok(r) {
        return Err(bad);
    }
    let (root, wide) = if r[15] >= 2 {
        let r = read(rsdp_phys, 36).ok_or(bad)?;
        if !sum_ok(r) {
            return Err(bad);
        }
        (u64_at(r, 24).ok_or(bad)?, true)
    } else {
        (u32_at(r, 16).ok_or(bad)? as u64, false)
    };
    let len = u32_at(read(root, HDR_LEN).ok_or(bad)?, 4).ok_or(bad)? as usize;
    let t = sdt(read(root, len).ok_or(bad)?, if wide { b"XSDT" } else { b"RSDT" })?;
    let step = if wide { 8 } else { 4 };
    for e in t[HDR_LEN..].chunks_exact(step) {
        let p = if wide { u64_at(e, 0) } else { u32_at(e, 0).map(|v| v as u64) }.ok_or(bad)?;
        let h = read(p, HDR_LEN).ok_or(bad)?;
        if &h[..4] != b"APIC" {
            continue;
        }
        let len = u32_at(h, 4).ok_or(bad)? as usize;
        return parse_madt(read(p, len).ok_or(bad)?);
    }
    Err(MTOS_ERR_NOT_FOUND)
}

/// find_madt over the HHDM.
///
/// # Safety
/// Every ACPI table reachable from rsdp_phys must lie in RAM mapped at
/// hhdm + phys and stay unmodified while parsing.
pub unsafe fn find_madt_hhdm(rsdp_phys: u64, hhdm: u64) -> Result<Madt, MtStatus> {
    let read = |phys: u64, len: usize| -> Option<&[u8]> {
        let va = hhdm.checked_add(phys)?;
        va.checked_add(len as u64)?;
        // SAFETY: the caller guarantees ACPI tables are mapped at hhdm + phys.
        Some(unsafe { core::slice::from_raw_parts(va as *const u8, len) })
    };
    find_madt(rsdp_phys, &read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(sig: &[u8; 4], body: &[u8], out: &mut [u8]) -> usize {
        let n = HDR_LEN + body.len();
        out[..n].fill(0);
        out[..4].copy_from_slice(sig);
        out[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        out[HDR_LEN..n].copy_from_slice(body);
        let s = out[..n].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        out[9] = 0u8.wrapping_sub(s);
        n
    }

    fn madt(out: &mut [u8]) -> usize {
        let mut body = [0u8; 8 + 12 + 10 + 10];
        body[0..4].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
        // IOAPIC id 0 at 0xFEC00000, gsi base 0.
        body[8..20].copy_from_slice(&[1, 12, 0, 0, 0, 0, 0xC0, 0xFE, 0, 0, 0, 0]);
        // ISO: ISA IRQ 0 -> GSI 2, conforming.
        body[20..30].copy_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
        // ISO: ISA IRQ 9 -> GSI 9, level, active low.
        body[30..40].copy_from_slice(&[2, 10, 0, 9, 9, 0, 0, 0, 0x0F, 0]);
        table(b"APIC", &body, out)
    }

    #[test]
    fn madt_routes() {
        let mut b = [0u8; 128];
        let n = madt(&mut b);
        let m = parse_madt(&b[..n]).unwrap();
        assert_eq!(m.lapic_addr, 0xFEE0_0000);
        assert_eq!(m.nioapic, 1);
        assert_eq!(m.ioapics[0].addr, 0xFEC0_0000);
        assert_eq!(m.isa_irq_route(0), Some(IrqRoute { gsi: 2, active_low: false, level: false }));
        assert_eq!(m.isa_irq_route(1), Some(IrqRoute { gsi: 1, active_low: false, level: false }));
        assert_eq!(m.isa_irq_route(9), Some(IrqRoute { gsi: 9, active_low: true, level: true }));
        assert_eq!(m.isa_irq_route(16), None);
    }

    #[test]
    fn madt_malformed() {
        let mut b = [0u8; 128];
        let n = madt(&mut b);
        for cut in 0..n {
            assert!(parse_madt(&b[..cut]).is_err(), "{cut}");
        }
        let mut c = b;
        c[20] ^= 1;
        assert_eq!(parse_madt(&c[..n]), Err(MTOS_ERR_BAD_FORMAT));
        // Entry with a zero length must not loop forever.
        let mut body = [0u8; 10];
        body[8] = 9;
        let n = table(b"APIC", &body, &mut c);
        assert_eq!(parse_madt(&c[..n]), Err(MTOS_ERR_BAD_FORMAT));
    }

    #[test]
    fn rsdp_to_madt() {
        // Physical memory: RSDP at 0, XSDT at 0x40, MADT at 0x80.
        let mut mem = [0u8; 256];
        let n = madt(&mut mem[0x80..]);
        assert!(n < 0x80);
        let mut x = [0u8; 64];
        let xl = table(b"XSDT", &0x80u64.to_le_bytes(), &mut x);
        mem[0x40..0x40 + xl].copy_from_slice(&x[..xl]);
        mem[..8].copy_from_slice(b"RSD PTR ");
        mem[15] = 2;
        mem[20..24].copy_from_slice(&36u32.to_le_bytes());
        mem[24..32].copy_from_slice(&0x40u64.to_le_bytes());
        let s = mem[..20].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        mem[8] = 0u8.wrapping_sub(s);
        let s = mem[..36].iter().fold(0u8, |a, &x| a.wrapping_add(x));
        mem[32] = 0u8.wrapping_sub(s);
        let read = |p: u64, len: usize| mem.get(p as usize..p as usize + len);
        let m = find_madt(0, &read).unwrap();
        assert_eq!(m.isa_irq_route(0).unwrap().gsi, 2);
        assert!(find_madt(1, &read).is_err());
    }
}
