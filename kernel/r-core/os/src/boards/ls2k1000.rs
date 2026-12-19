//! Loongson 2K1000 board support.

use core::arch::asm;

use crate::config::DMW0_UNCACHE_BASE;

/// Reference timer clock exposed by the LS2K1000 board device tree.
pub const CLOCK_FREQ: usize = 100_000_000;

/// Return the active timer frequency in Hz.
#[inline]
pub fn clock_freq() -> usize {
    CLOCK_FREQ
}

/// This board accesses UART/PCI/AHCI through LoongArch direct-mapped windows,
/// so no additional linear MMIO regions are required in the kernel page table.
pub const MMIO: &[(usize, usize)] = &[];

const PMC_BASE: usize = 0x1fe2_7000;
const PMC_POWEROFF: usize = PMC_BASE + 0x14;
const PMC_POWEROFF_VALUE: u32 = 0x3c00;

/// Trait kept for compatibility with the existing shutdown call sites.
pub trait QEMUExit {
    /// Exit or power off the machine with the given code.
    fn exit(&self, code: u32) -> !;
    /// Exit reporting success.
    fn exit_success(&self) -> !;
    /// Exit reporting failure.
    fn exit_failure(&self) -> !;
}

/// LS2K1000 shutdown handle.
pub struct Loongson2k1000;

impl Loongson2k1000 {
    /// Create an instance.
    pub const fn new() -> Self {
        Self
    }
}

impl QEMUExit for Loongson2k1000 {
    fn exit(&self, _code: u32) -> ! {
        let reg = (DMW0_UNCACHE_BASE | PMC_POWEROFF) as *mut u32;
        unsafe {
            reg.write_volatile(PMC_POWEROFF_VALUE);
            loop {
                asm!("idle 0", options(nomem, nostack));
            }
        }
    }

    fn exit_success(&self) -> ! {
        self.exit(0)
    }

    fn exit_failure(&self) -> ! {
        self.exit(1)
    }
}

/// Global board exit handle used when initproc terminates.
pub const QEMU_EXIT_HANDLE: Loongson2k1000 = Loongson2k1000::new();
