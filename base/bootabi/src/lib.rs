// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![no_std]
#![forbid(unsafe_code)]

use core::mem::size_of;

pub const BOOT_ABI_VERSION: u32 = 1;

// Kernel virtual layout, identical on amd64 and aarch64 (48-bit upper half).
// MMIO is mapped at MMIO_BASE + phys, never through the RAM-only HHDM.
pub const HHDM_BASE: u64 = 0xFFFF_8000_0000_0000;
pub const MMIO_BASE: u64 = 0xFFFF_C000_0000_0000;
pub const KERNEL_VIRT_BASE: u64 = 0xFFFF_FFFF_8000_0000;
pub const BOOT_STACK_SIZE: u64 = 256 * 1024;
// One unmapped page separates the stack top from the kernel image; the page
// below the stack is an unmapped guard.
pub const BOOT_STACK_TOP: u64 = KERNEL_VIRT_BASE - 0x1000;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootArch {
    Amd64 = 0,
    Aarch64 = 1,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareKind {
    Acpi = 0,
    DeviceTree = 1,
    Both = 2,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootMemoryKind {
    Usable = 0,
    BootReclaimable = 1,
    BootBundle = 2,
    KernelImage = 3,
    PageTables = 4,
    FirmwareData = 5,
    FirmwareRuntime = 6,
    Reserved = 7,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootMemoryRegion {
    pub phys_start: u64,
    pub page_count: u64,
    pub kind: u32,
    pub attrs: u32,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootPixelFormat {
    None = 0,
    Rgbx8888 = 1,
    Bgrx8888 = 2,
    Bitmask = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootFramebuffer {
    pub phys_base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride_pixels: u32,
    pub pixel_format: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub reserved_mask: u32,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlyUartKind {
    None = 0,
    IoPort16550 = 1,
    Pl011 = 2,
    MiniUart = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootInfo {
    pub abi_version: u32,
    pub struct_size: u32,
    pub arch: u32,
    pub firmware_kind: u32,
    pub flags: u32,
    pub reserved0: u32,

    pub mem_map_ptr: u64,
    pub mem_map_len: u64,

    pub kernel_phys_base: u64,
    pub kernel_virt_base: u64,
    pub kernel_size: u64,
    pub hhdm_offset: u64,

    pub acpi_rsdp_phys: u64,
    pub dtb_phys: u64,

    pub boot_bundle_phys: u64,
    pub boot_bundle_len: u64,

    pub framebuffer: BootFramebuffer,

    pub early_uart_phys: u64,
    pub early_uart_kind: u32,
    pub early_uart_baud: u32,

    pub runtime_services_phys: u64,
}

pub const MTDB_MAGIC: [u8; 4] = *b"MTDB";
pub const MTDB_VERSION: u32 = 1;
pub const MTDB_NAME_MAX: usize = 62;
pub const MTDB_FLAG_BOOT_CRITICAL: u32 = 1 << 0;

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootBundleKind {
    SysDriver = 1,
    Dll = 2,
    Exe = 3,
    Blob = 4,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootBundleHeader {
    pub magic: [u8; 4],
    pub version: u32,
    pub entry_count: u32,
    pub header_bytes: u32,
    pub total_bytes: u64,
    pub reserved: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootBundleEntry {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub size: u64,
    pub name_len: u16,
    pub name: [u8; MTDB_NAME_MAX],
}

// Layouts are shared with the bootloader and must never drift.
const _: () = assert!(size_of::<BootMemoryRegion>() == 24);
const _: () = assert!(size_of::<BootFramebuffer>() == 48);
const _: () = assert!(size_of::<BootInfo>() == 176);
const _: () = assert!(core::mem::offset_of!(BootInfo, framebuffer) == 104);
const _: () = assert!(size_of::<BootBundleHeader>() == 32);
const _: () = assert!(size_of::<BootBundleEntry>() == 88);

pub const MTDB_HEADER_LEN: usize = 32;
pub const MTDB_ENTRY_LEN: usize = 88;
const PAGE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleError {
    Truncated,
    Magic,
    Version,
    HeaderSize,
    Kind,
    Name,
    DuplicateName,
    Range,
    Overlap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleEntry<'a> {
    pub kind: u32,
    pub flags: u32,
    pub name: &'a str,
    pub data: &'a [u8],
}

/// A validated boot.bnd image.
#[derive(Debug, Clone, Copy)]
pub struct Bundle<'a> {
    bytes: &'a [u8],
    count: usize,
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn le64(b: &[u8], o: usize) -> u64 {
    let mut a = [0; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

impl<'a> Bundle<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Bundle<'a>, BundleError> {
        if bytes.len() < MTDB_HEADER_LEN {
            return Err(BundleError::Truncated);
        }
        if bytes[0..4] != MTDB_MAGIC {
            return Err(BundleError::Magic);
        }
        if le32(bytes, 4) != MTDB_VERSION || le64(bytes, 24) != 0 {
            return Err(BundleError::Version);
        }
        let count = le32(bytes, 8) as usize;
        let hdr = count
            .checked_mul(MTDB_ENTRY_LEN)
            .and_then(|n| n.checked_add(MTDB_HEADER_LEN))
            .ok_or(BundleError::HeaderSize)?;
        if le32(bytes, 12) as usize != hdr {
            return Err(BundleError::HeaderSize);
        }
        let total = le64(bytes, 16);
        if total > bytes.len() as u64 || (hdr as u64) > total {
            return Err(BundleError::Truncated);
        }
        let b = Bundle { bytes: &bytes[..total as usize], count };
        for i in 0..count {
            let (e, start) = b.raw(i)?;
            for j in 0..i {
                let (f, fstart) = b.raw(j)?;
                if e.name == f.name {
                    return Err(BundleError::DuplicateName);
                }
                let (end, fend) = (start + e.data.len() as u64, fstart + f.data.len() as u64);
                if start < fend && fstart < end {
                    return Err(BundleError::Overlap);
                }
            }
        }
        Ok(b)
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    // Entry i, fully checked, with its payload offset.
    fn raw(&self, i: usize) -> Result<(BundleEntry<'a>, u64), BundleError> {
        let o = MTDB_HEADER_LEN + i * MTDB_ENTRY_LEN;
        let e = &self.bytes[o..o + MTDB_ENTRY_LEN];
        let kind = le32(e, 0);
        if !(BootBundleKind::SysDriver as u32..=BootBundleKind::Blob as u32).contains(&kind) {
            return Err(BundleError::Kind);
        }
        let (off, size) = (le64(e, 8), le64(e, 16));
        let hdr = (MTDB_HEADER_LEN + self.count * MTDB_ENTRY_LEN) as u64;
        let end = off.checked_add(size).ok_or(BundleError::Range)?;
        if size == 0 || off < hdr || off % PAGE != 0 || end > self.bytes.len() as u64 {
            return Err(BundleError::Range);
        }
        let n = u16::from_le_bytes([e[24], e[25]]) as usize;
        if n == 0 || n > MTDB_NAME_MAX {
            return Err(BundleError::Name);
        }
        let name = core::str::from_utf8(&e[26..26 + n]).map_err(|_| BundleError::Name)?;
        if name.contains(['\\', '/', '\0']) {
            return Err(BundleError::Name);
        }
        let data = &self.bytes[off as usize..end as usize];
        Ok((BundleEntry { kind, flags: le32(e, 4), name, data }, off))
    }

    pub fn get(&self, i: usize) -> Option<BundleEntry<'a>> {
        if i >= self.count {
            return None;
        }
        self.raw(i).ok().map(|(e, _)| e)
    }

    pub fn find(&self, name: &str) -> Option<BundleEntry<'a>> {
        (0..self.count).filter_map(|i| self.get(i)).find(|e| e.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Header + n entries, payloads at 4 KiB, 8 KiB, ...
    fn bundle(names: &[&str]) -> [u8; 4 * 4096] {
        let mut b = [0u8; 4 * 4096];
        let n = names.len();
        b[0..4].copy_from_slice(b"MTDB");
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b[8..12].copy_from_slice(&(n as u32).to_le_bytes());
        b[12..16].copy_from_slice(&((32 + 88 * n) as u32).to_le_bytes());
        b[16..24].copy_from_slice(&((4096 * (n + 1)) as u64).to_le_bytes());
        for (i, name) in names.iter().enumerate() {
            let e = 32 + 88 * i;
            b[e..e + 4].copy_from_slice(&1u32.to_le_bytes());
            b[e + 8..e + 16].copy_from_slice(&((4096 * (i + 1)) as u64).to_le_bytes());
            b[e + 16..e + 24].copy_from_slice(&100u64.to_le_bytes());
            b[e + 24..e + 26].copy_from_slice(&(name.len() as u16).to_le_bytes());
            b[e + 26..e + 26 + name.len()].copy_from_slice(name.as_bytes());
            b[4096 * (i + 1)] = i as u8 + 1;
        }
        b
    }

    #[test]
    fn valid() {
        let b = bundle(&["sys-virtio-blk.sys", "sys-fat.sys"]);
        let p = Bundle::parse(&b).unwrap();
        assert_eq!(p.len(), 2);
        let e = p.find("sys-fat.sys").unwrap();
        assert_eq!((e.kind, e.data.len(), e.data[0]), (1, 100, 2));
        assert!(Bundle::parse(&bundle(&[])).unwrap().is_empty());
    }

    #[test]
    fn rejects() {
        let ok = bundle(&["a", "b"]);
        let cases: [(usize, &[u8], BundleError); 10] = [
            (0, b"MTDX", BundleError::Magic),
            (4, &2u32.to_le_bytes(), BundleError::Version),
            (12, &33u32.to_le_bytes(), BundleError::HeaderSize),
            (16, &(1u64 << 40).to_le_bytes(), BundleError::Truncated),
            (32, &5u32.to_le_bytes(), BundleError::Kind),
            (32 + 8, &4097u64.to_le_bytes(), BundleError::Range),
            (32 + 16, &0u64.to_le_bytes(), BundleError::Range),
            (32 + 16, &(1u64 << 20).to_le_bytes(), BundleError::Range),
            (32 + 24, &63u16.to_le_bytes(), BundleError::Name),
            (32 + 26, b"/", BundleError::Name),
        ];
        for (off, v, want) in cases {
            let mut b = ok;
            b[off..off + v.len()].copy_from_slice(v);
            assert_eq!(Bundle::parse(&b).err(), Some(want), "{off}");
        }
        let mut b = ok;
        b[120 + 26] = b'a';
        assert_eq!(Bundle::parse(&b).err(), Some(BundleError::DuplicateName));
        let mut b = ok;
        b[120 + 8..120 + 16].copy_from_slice(&4096u64.to_le_bytes());
        assert_eq!(Bundle::parse(&b).err(), Some(BundleError::Overlap));
        assert_eq!(Bundle::parse(&ok[..31]).err(), Some(BundleError::Truncated));
        let mut b = ok;
        b[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Bundle::parse(&b).is_err());
    }
}
