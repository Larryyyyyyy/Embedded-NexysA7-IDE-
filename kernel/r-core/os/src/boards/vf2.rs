//! StarFive VisionFive 2 board support.

/// Supervisor timer frequency reported by the JH7110 device tree.
pub const CLOCK_FREQ: usize = 4_000_000;

/// Return the active supervisor timer frequency in Hz.
#[inline]
pub fn clock_freq() -> usize {
    CLOCK_FREQ
}

/// MMIO regions mapped into the kernel address space.
pub const MMIO: &[(usize, usize)] = &[(0x1000_0000, 0x1_0000), (0x1602_0000, 0x1_0000)];

/// Exit interface shared with the QEMU board implementation.
pub trait QEMUExit {
    /// Stop execution with the supplied status code.
    fn exit(&self, code: u32) -> !;
    /// Stop execution after successful completion.
    fn exit_success(&self) -> !;
    /// Stop execution after failed completion.
    fn exit_failure(&self) -> !;
}

/// VisionFive 2 shutdown handle.
pub struct VisionFive2;

impl QEMUExit for VisionFive2 {
    fn exit(&self, _code: u32) -> ! {
        crate::sbi::shutdown()
    }

    fn exit_success(&self) -> ! {
        self.exit(0)
    }

    fn exit_failure(&self) -> ! {
        self.exit(1)
    }
}

/// Global board exit handle used when initproc terminates.
pub const QEMU_EXIT_HANDLE: VisionFive2 = VisionFive2;
