// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! mtoskrnl.exe, the composition root: wires the HAL, cores and servers
//! together and boots.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::missing_safety_doc)]
#![no_main]

extern crate alloc;

mod boot;
mod check;
mod syscall;

use base_abi::MT_KIND_KRNL;
use base_bootabi::{BOOT_ABI_VERSION, BootInfo};

#[repr(C, align(4))]
struct MtNote {
    namesz: u32,
    descsz: u32,
    kind: u32,
    name: [u8; 8],
    desc: [u32; 2],
}

#[global_allocator]
static HEAP: mtoskrnl_ke_vm::Heap = mtoskrnl_ke_vm::Heap;

#[unsafe(link_section = ".mtnote")]
#[used]
static NOTE: MtNote = MtNote { namesz: 5, descsz: 8, kind: MT_KIND_KRNL, name: *b"MTOS\0\0\0\0", desc: [BOOT_ABI_VERSION, 0] };

#[unsafe(no_mangle)]
extern "C" fn _start(info: &'static BootInfo) -> ! {
    boot::run(info);
    halt()
}

fn halt() -> ! {
    loop {
        mtoskrnl_hal_core::HalCpuCore::halt(&mtoskrnl_hal::CPU);
    }
}

#[panic_handler]
fn panic(p: &core::panic::PanicInfo) -> ! {
    boot::panic(p);
    halt()
}
