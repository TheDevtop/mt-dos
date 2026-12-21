// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Sections: every frame allocated when the section is made (13A). A file
//! section is read in full through its BackingPager at creation.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

use base_abi::{MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MTOS_PROT_EXEC, MTOS_PROT_READ, MTOS_PROT_WRITE, MtStatus};
use mtoskrnl_hal_core::PhysAddr;
use mtoskrnl_ke_ts::Mutex;
use mtoskrnl_ke_vm::{self as vm, alloc_frame, frame_ptr, free_frame};

pub const PAGE: usize = 4096;

/// Supplies a file section's bytes (4A). M1 reads the whole file when the
/// section is made; Phase 2 will page in through the same trait.
pub trait BackingPager {
    /// Reads up to buf.len() bytes at offset; 0 means end of file.
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus>;
}

impl BackingPager for &[u8] {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, MtStatus> {
        let d = self.get(offset as usize..).unwrap_or(&[]);
        let n = d.len().min(buf.len());
        buf[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }
}

pub fn valid_prot(prot: u32) -> bool {
    prot & !(MTOS_PROT_READ | MTOS_PROT_WRITE | MTOS_PROT_EXEC) == 0
        && prot & MTOS_PROT_READ != 0
        && prot & (MTOS_PROT_WRITE | MTOS_PROT_EXEC) != MTOS_PROT_WRITE | MTOS_PROT_EXEC
}

/// What a section's frames are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mem {
    /// Frames of its own.
    Ram,
    /// A device's registers: not RAM, not owned, mapped uncached.
    Device,
    /// One physically contiguous run of its own, for a device to reach.
    Dma,
}

pub struct Section {
    frames: Vec<PhysAddr>,
    size: u64,
    prot: u32,
    // File-backed: writable views get a private copy.
    file: bool,
    mem: Mem,
}

impl Drop for Section {
    fn drop(&mut self) {
        match self.mem {
            Mem::Ram => self.frames.iter().for_each(|&f| free_frame(f)),
            Mem::Dma => vm::free_dma(self.frames[0], self.frames.len() * PAGE),
            Mem::Device => {}
        }
    }
}

fn page_of(pa: PhysAddr) -> &'static mut [u8] {
    // SAFETY: pa is a frame this section owns, mapped in the HHDM; the
    // kernel only touches it while building the section or for writes the
    // section's owner asked for.
    unsafe { core::slice::from_raw_parts_mut(frame_ptr(pa), PAGE) }
}

impl Section {
    fn alloc(size: u64, prot: u32, file: bool) -> Result<Section, MtStatus> {
        if size == 0 || !valid_prot(prot) {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let n = usize::try_from(size.div_ceil(PAGE as u64)).map_err(|_| MTOS_ERR_NO_MEM)?;
        let mut s = Section { frames: Vec::new(), size, prot, file, mem: Mem::Ram };
        s.frames.try_reserve_exact(n).map_err(|_| MTOS_ERR_NO_MEM)?;
        for _ in 0..n {
            s.frames.push(alloc_frame()?);
        }
        Ok(s)
    }

    /// Zeroed anonymous memory.
    pub fn anon(size: u64, prot: u32) -> Result<Arc<Section>, MtStatus> {
        Ok(Arc::new(Section::alloc(size, prot, false)?))
    }

    /// The device registers at [pa, pa + size), page-aligned, read-write.
    pub fn device(pa: u64, size: u64) -> Result<Arc<Section>, MtStatus> {
        if size == 0 || pa % PAGE as u64 != 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let n = usize::try_from(size.div_ceil(PAGE as u64)).map_err(|_| MTOS_ERR_INVALID_ARG)?;
        pa.checked_add((n * PAGE) as u64).ok_or(MTOS_ERR_INVALID_ARG)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(n).map_err(|_| MTOS_ERR_NO_MEM)?;
        frames.extend((0..n).map(|i| PhysAddr(pa + (i * PAGE) as u64)));
        let prot = MTOS_PROT_READ | MTOS_PROT_WRITE;
        Ok(Arc::new(Section { frames, size, prot, file: false, mem: Mem::Device }))
    }

    /// size bytes of zeroed, physically contiguous memory below max_phys
    /// (and below what the platform's DMA reaches), read-write.
    pub fn dma(size: u64, max_phys: u64) -> Result<Arc<Section>, MtStatus> {
        let n = usize::try_from(size.div_ceil(PAGE as u64)).map_err(|_| MTOS_ERR_NO_MEM)?;
        if n == 0 {
            return Err(MTOS_ERR_INVALID_ARG);
        }
        let mut frames = Vec::new();
        frames.try_reserve_exact(n).map_err(|_| MTOS_ERR_NO_MEM)?;
        let (pa, va) = vm::alloc_dma(n * PAGE, PAGE, max_phys)?;
        // SAFETY: the run is ours, n pages, mapped in the HHDM at va.
        unsafe { core::ptr::write_bytes(va.0 as *mut u8, 0, n * PAGE) };
        // No dirty line may later land on what the device writes.
        vm::dma_sync(va, n * PAGE, true);
        frames.extend((0..n).map(|i| PhysAddr(pa.0 + (i * PAGE) as u64)));
        let prot = MTOS_PROT_READ | MTOS_PROT_WRITE;
        Ok(Arc::new(Section { frames, size, prot, file: false, mem: Mem::Dma }))
    }

    /// size bytes read through pager; a short file leaves the rest zero.
    pub fn file(size: u64, prot: u32, pager: &mut dyn BackingPager) -> Result<Arc<Section>, MtStatus> {
        let s = Section::alloc(size, prot, true)?;
        let mut off = 0u64;
        'pages: for &f in &s.frames {
            let p = page_of(f);
            let want = (size - off).min(PAGE as u64) as usize;
            let mut got = 0;
            while got < want {
                let n = pager.read(off + got as u64, &mut p[got..want])?;
                if n == 0 {
                    break 'pages;
                }
                got += n;
            }
            off += PAGE as u64;
        }
        Ok(Arc::new(s))
    }

    /// A private anonymous copy of pages [first, first + n).
    pub(crate) fn copy(&self, first: usize, n: usize) -> Result<Arc<Section>, MtStatus> {
        let c = Section::alloc((n * PAGE) as u64, (self.prot | MTOS_PROT_WRITE) & !MTOS_PROT_EXEC, false)?;
        for (i, &f) in c.frames.iter().enumerate() {
            page_of(f).copy_from_slice(page_of(self.frames[first + i]));
        }
        Ok(Arc::new(c))
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn pages(&self) -> usize {
        self.frames.len()
    }

    pub fn prot(&self) -> u32 {
        self.prot
    }

    pub fn is_file(&self) -> bool {
        self.file
    }

    pub fn mem(&self) -> Mem {
        self.mem
    }

    pub(crate) fn frame(&self, page: usize) -> PhysAddr {
        self.frames[page]
    }

    pub(crate) fn write(&self, page: usize, off: usize, data: &[u8]) {
        page_of(self.frames[page])[off..off + data.len()].copy_from_slice(data);
    }
}

/// One PT_LOAD of an image, as the ELF says it.
#[derive(Debug, Clone, Copy)]
pub struct Seg {
    pub vaddr: u64,
    pub memsz: u64,
    pub offset: u64,
    pub filesz: u64,
    pub prot: u32,
}

/// A validated executable image: its file section and how to lay it out.
pub struct Image {
    pub section: Arc<Section>,
    pub segs: Vec<Seg>,
    pub entry: u64,
}

// Registries are leaves: rank 45, never held across anything else.
static RINGS: Mutex<(u64, BTreeMap<u64, Arc<Section>>)> = Mutex::new(45, (0, BTreeMap::new()));
static MTDLL: Mutex<Option<Arc<Image>>> = Mutex::new(45, None);

/// Publishes a ring section under a fresh opaque id for MtMapRing.
pub fn register_ring(s: Arc<Section>) -> u64 {
    let mut r = RINGS.lock();
    r.0 += 1;
    let id = r.0;
    r.1.insert(id, s);
    id
}

pub fn unregister_ring(id: u64) {
    RINGS.lock().1.remove(&id);
}

pub(crate) fn ring(id: u64) -> Option<Arc<Section>> {
    RINGS.lock().1.get(&id).cloned()
}

/// The C:\MTOS\Library\mtos.dll cache slot, mapped into every new process.
pub fn set_mtdll(img: Image) {
    *MTDLL.lock() = Some(Arc::new(img));
}

pub fn mtdll() -> Option<Arc<Image>> {
    MTDLL.lock().clone()
}
