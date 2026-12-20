// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! PSCI 0.2+ calls into the firmware, through the conduit its device tree
//! names.

use core::arch::asm;

const SYSTEM_OFF: u64 = 0x8400_0008;
const SYSTEM_RESET: u64 = 0x8400_0009;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Psci {
    Smc,
    Hvc,
}

impl Psci {
    /// Returns only if the firmware refuses.
    pub fn system_off(self) {
        self.call(SYSTEM_OFF);
    }

    /// Returns only if the firmware refuses.
    pub fn system_reset(self) {
        self.call(SYSTEM_RESET);
    }

    fn call(self, f: u64) {
        // SAFETY: SYSTEM_OFF and SYSTEM_RESET take no arguments and touch
        // no memory of ours; SMCCC lets the firmware clobber x0-x17.
        unsafe {
            match self {
                Psci::Smc => asm!("smc #0", inout("x0") f => _, clobber_abi("C"), options(nomem, nostack)),
                Psci::Hvc => asm!("hvc #0", inout("x0") f => _, clobber_abi("C"), options(nomem, nostack)),
            }
        }
    }
}
