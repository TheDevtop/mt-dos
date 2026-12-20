// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The loaded modules: a fixed table, so startup needs no heap. The exe
//! is slot 0 and mtos.dll slot 1; DT_NEEDED and LdrLoad modules follow,
//! and symbols are looked up in slot order.

use base_abi::{
    MTOS_ERR_BAD_FORMAT, MTOS_ERR_INVALID_ARG, MTOS_ERR_NO_MEM, MTOS_ERR_NOT_FOUND, MTOS_ERR_UNSUPPORTED, MTOS_PROT_READ,
    MtStatus,
};
use mtdll_rt::{Mutex, tls};
use mtdll_sys as sys;

use crate::elf::{self, Image, NEEDED, Sym};
use crate::reloc;

pub const MODULES: usize = 32;
pub const EXE: usize = 0;
pub const DLL: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    // Its DT_NEEDED are being loaded: meeting it again is a cycle (26B).
    Loading,
    // Mapped with its DT_NEEDED; not yet relocated or initialized.
    Loaded,
    Ready,
    // Released: waiting to be finalized and unmapped.
    Dying,
}

#[derive(Clone, Copy)]
pub struct Module {
    pub img: Image,
    // The reservation to unmap; (0, 0) for an image the kernel mapped.
    pub span: (usize, usize),
    deps: [u8; NEEDED],
    ndeps: usize,
    refs: u32,
    pub state: State,
    // The exe, mtos.dll and the exe's DT_NEEDED: never unloaded.
    pinned: bool,
    // Init order from 1; 0 until its DT_INIT_ARRAY has run.
    pub seq: u32,
    pub tls_off: isize,
}

pub struct Registry {
    mods: [Option<Module>; MODULES],
    seq: u32,
    // Released modules, dependents before their dependencies.
    dying: [u8; MODULES],
    ndying: usize,
}

pub static REGISTRY: Mutex<Registry> = Mutex::new(Registry { mods: [None; MODULES], seq: 0, dying: [0; MODULES], ndying: 0 });

impl Registry {
    pub fn module(&self, i: usize) -> Option<&Module> {
        self.mods.get(i)?.as_ref()
    }

    fn insert(&mut self, img: Image, span: (usize, usize), pinned: bool) -> Result<usize, MtStatus> {
        let i = self.mods.iter().position(Option::is_none).ok_or(MTOS_ERR_NO_MEM)?;
        let m = Module { img, span, deps: [0; NEEDED], ndeps: 0, refs: 1, state: State::Loading, pinned, seq: 0, tls_off: 0 };
        self.mods[i] = Some(m);
        Ok(i)
    }

    /// Adds an image the kernel mapped: the exe, then mtos.dll.
    pub fn seed(&mut self, img: Image) -> Result<usize, MtStatus> {
        self.insert(img, (0, 0), true)
    }

    fn find(&self, name: &[u8]) -> Option<usize> {
        self.mods.iter().position(|m| {
            m.as_ref().is_some_and(|m| m.state != State::Dying && m.img.soname().is_some_and(|s| s.eq_ignore_ascii_case(name)))
        })
    }

    /// The module named name, mapped from \lib\ with its DT_NEEDED if it
    /// is not loaded yet: one more reference to it. pinned is for the
    /// exe's DT_NEEDED, which alone may have PT_TLS (27A).
    pub fn load(&mut self, name: &[u8], pinned: bool) -> Result<usize, MtStatus> {
        if let Some(i) = self.find(name) {
            let Some(m) = &mut self.mods[i] else {
                return Err(MTOS_ERR_NOT_FOUND);
            };
            if m.state == State::Loading {
                return Err(MTOS_ERR_BAD_FORMAT);
            }
            m.refs += 1;
            return Ok(i);
        }
        let (img, span) = elf::map_dll(name)?;
        let r = if !img.soname().is_some_and(|s| s.eq_ignore_ascii_case(name)) {
            Err(MTOS_ERR_BAD_FORMAT)
        } else if img.tls.is_some() && !pinned {
            Err(MTOS_ERR_UNSUPPORTED)
        } else {
            self.insert(img, span, pinned)
        };
        let i = match r {
            Ok(i) => i,
            Err(e) => {
                // SAFETY: nothing has used the image.
                let _ = unsafe { sys::unmap_view(span.0, span.1) };
                return Err(e);
            }
        };
        self.load_deps(i)?;
        Ok(i)
    }

    /// Loads module i's DT_NEEDED and marks it Loaded. On failure i is
    /// released, and what it had loaded with it.
    pub fn load_deps(&mut self, i: usize) -> Result<(), MtStatus> {
        let Some(m) = self.mods[i] else {
            return Err(MTOS_ERR_INVALID_ARG);
        };
        for name in m.img.needed() {
            match name.ok_or(MTOS_ERR_BAD_FORMAT).and_then(|n| self.load(n, m.pinned)) {
                Ok(d) => {
                    if let Some(m) = &mut self.mods[i] {
                        m.deps[m.ndeps] = d as u8;
                        m.ndeps += 1;
                    }
                }
                Err(e) => {
                    self.release(i);
                    return Err(e);
                }
            }
        }
        if let Some(m) = &mut self.mods[i] {
            m.state = State::Loaded;
        }
        Ok(())
    }

    /// Drops a reference to module i. At none it goes on the dying list,
    /// and so do the references it held.
    pub fn release(&mut self, i: usize) {
        let Some(m) = &mut self.mods[i] else {
            return;
        };
        if m.pinned {
            return;
        }
        m.refs -= 1;
        if m.refs > 0 {
            return;
        }
        m.state = State::Dying;
        let (deps, n) = (m.deps, m.ndeps);
        self.dying[self.ndying] = i as u8;
        self.ndying += 1;
        for &d in &deps[..n] {
            self.release(d as usize);
        }
    }

    /// The next dying module, taken out of the table: the caller runs its
    /// DT_FINI_ARRAY (if its init ran) and unmaps it, without the lock.
    pub fn take_dying(&mut self) -> Option<Module> {
        if self.ndying == 0 {
            return None;
        }
        let i = self.dying[0] as usize;
        self.dying.copy_within(1..self.ndying, 0);
        self.ndying -= 1;
        self.mods[i].take()
    }

    /// Relocates every Loaded module and makes its RELRO read-only. The
    /// startup modules get their static TLS first, the exe's block first.
    pub fn link(&mut self) -> Result<(), MtStatus> {
        let loaded = |m: &Option<Module>| m.as_ref().is_some_and(|m| m.state == State::Loaded);
        for m in self.mods.iter_mut().flatten().filter(|m| m.state == State::Loaded) {
            if let Some(t) = m.img.tls {
                m.tls_off = tls::add(t.template, t.filesz, t.memsz, t.align)?;
            }
        }
        for i in 0..MODULES {
            if loaded(&self.mods[i]) {
                reloc::relocate(self, i)?;
            }
        }
        for m in self.mods.iter().flatten().filter(|m| m.state == State::Loaded) {
            let (lo, hi) = m.img.relro;
            if hi > lo {
                // SAFETY: the RELRO pages hold relocated data that nothing
                // writes after.
                unsafe { sys::protect_view(lo, hi - lo, MTOS_PROT_READ) }?;
            }
        }
        Ok(())
    }

    /// Marks root and the Loaded modules under it Ready, dependencies
    /// first, appending their DT_INIT_ARRAYs to inits in that order.
    pub fn ready(&mut self, root: usize, inits: &mut [(usize, usize); MODULES], n: &mut usize) {
        let Some(m) = self.mods[root] else {
            return;
        };
        if m.state != State::Loaded {
            return;
        }
        for &d in &m.deps[..m.ndeps] {
            self.ready(d as usize, inits, n);
        }
        self.seq += 1;
        if let Some(m) = &mut self.mods[root] {
            m.state = State::Ready;
            m.seq = self.seq;
        }
        inits[*n] = m.img.init;
        *n += 1;
    }

    /// The Ready module with the greatest init order below seq: (its
    /// order, its DT_FINI_ARRAY).
    pub fn before(&self, seq: u32) -> Option<(u32, (usize, usize))> {
        self.mods.iter().flatten().filter(|m| m.state == State::Ready && m.seq < seq).max_by_key(|m| m.seq).map(|m| (m.seq, m.img.fini))
    }

    /// The module an LdrLoad handle names.
    pub fn handle(&self, h: u64) -> Result<usize, MtStatus> {
        let i = usize::try_from(h).ok().and_then(|h| h.checked_sub(1)).ok_or(MTOS_ERR_INVALID_ARG)?;
        match self.module(i) {
            Some(m) if m.state == State::Ready => Ok(i),
            _ => Err(MTOS_ERR_INVALID_ARG),
        }
    }

    pub fn pinned(&self, i: usize) -> bool {
        self.module(i).is_some_and(|m| m.pinned)
    }

    /// The module and symbol that symbol index sym of module i binds to:
    /// itself for local ones, else the first module exporting the name.
    /// None for an undefined weak symbol.
    pub fn resolve(&self, i: usize, sym: u32) -> Result<Option<(usize, Sym)>, MtStatus> {
        let bad = MTOS_ERR_BAD_FORMAT;
        let img = &self.module(i).ok_or(bad)?.img;
        if sym == 0 {
            return Ok(Some((i, Sym::NONE)));
        }
        let s = img.sym(sym).ok_or(bad)?;
        if s.is_local() {
            return Ok(Some((i, s)));
        }
        let name = img.sym_name(&s).ok_or(bad)?;
        for (j, m) in self.mods.iter().enumerate() {
            let Some(m) = m else {
                continue;
            };
            if m.state == State::Dying {
                continue;
            }
            if let Some(t) = m.img.lookup(name) {
                return Ok(Some((j, t)));
            }
        }
        if s.is_weak() { Ok(None) } else { Err(MTOS_ERR_NOT_FOUND) }
    }

    /// LdrGetSymbol: the address of what module i exports as name.
    pub fn symbol(&self, i: usize, name: &[u8]) -> Result<usize, MtStatus> {
        let m = self.module(i).ok_or(MTOS_ERR_INVALID_ARG)?;
        let s = m.img.lookup(name).ok_or(MTOS_ERR_NOT_FOUND)?;
        // Its address differs per thread (no dynamic TLS, 27A).
        if s.is_tls() {
            return Err(MTOS_ERR_UNSUPPORTED);
        }
        m.img.bias.checked_add(s.value as usize).ok_or(MTOS_ERR_BAD_FORMAT)
    }
}
