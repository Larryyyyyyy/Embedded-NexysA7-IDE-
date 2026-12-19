//! QEMU virt machine (RISC-V and LoongArch).

#[cfg(target_arch = "riscv64")]
/// CPU timer frequency on `qemu-system-riscv64 -machine virt`.
pub const CLOCK_FREQ: usize = 12_500_000;

#[cfg(target_arch = "loongarch64")]
/// CPU timer frequency on LoongArch QEMU virt (constant timer).
pub const CLOCK_FREQ: usize = 100_000_000;

/// Return the active supervisor timer frequency in Hz.
#[inline]
pub fn clock_freq() -> usize {
    CLOCK_FREQ
}

#[cfg(target_arch = "riscv64")]
/// MMIO regions mapped into kernel address space.
pub const MMIO: &[(usize, usize)] = &[
    (0x0010_0000, 0x00_2000), // VIRT_TEST / RTC
    (0x1000_1000, 0x00_1000), // VirtIO block
];

#[cfg(target_arch = "loongarch64")]
/// MMIO regions mapped into kernel address space.
pub const MMIO: &[(usize, usize)] = &[
    (0x1000_1000, 0x00_1000), // VirtIO block
];

// ref: https://github.com/andre-richter/qemu-exit
use core::arch::asm;

const EXIT_SUCCESS: u32 = 0x5555;
#[cfg(target_arch = "riscv64")]
const EXIT_FAILURE_FLAG: u32 = 0x3333;
#[cfg(target_arch = "riscv64")]
const EXIT_FAILURE: u32 = exit_code_encode(1);
#[cfg(target_arch = "riscv64")]
const EXIT_RESET: u32 = 0x7777;

/// Trait for exiting QEMU from the kernel (autograde / CI shutdown protocol).
pub trait QEMUExit {
    /// Exit with specified return code.
    fn exit(&self, code: u32) -> !;
    /// Exit QEMU reporting success.
    fn exit_success(&self) -> !;
    /// Exit QEMU reporting failure.
    fn exit_failure(&self) -> !;
}

/// Encode the exit code using EXIT_FAILURE_FLAG (RISC-V test finisher).
#[cfg(target_arch = "riscv64")]
const fn exit_code_encode(code: u32) -> u32 {
    (code << 16) | EXIT_FAILURE_FLAG
}

#[cfg(target_arch = "riscv64")]
/// RISC-V64 QEMU sifive_test exit device.
pub struct RISCV64 {
    /// Physical MMIO address of the test device.
    addr: u64,
}

#[cfg(target_arch = "riscv64")]
impl RISCV64 {
    /// Create an instance.
    pub const fn new(addr: u64) -> Self {
        RISCV64 { addr }
    }
}

#[cfg(target_arch = "riscv64")]
impl QEMUExit for RISCV64 {
    fn exit(&self, code: u32) -> ! {
        let code_new = match code {
            EXIT_SUCCESS | EXIT_FAILURE | EXIT_RESET => code,
            _ => exit_code_encode(code),
        };

        unsafe {
            asm!(
                "sw {0}, 0({1})",
                in(reg) code_new,
                in(reg) self.addr
            );

            loop {
                asm!("wfi", options(nomem, nostack));
            }
        }
    }

    fn exit_success(&self) -> ! {
        self.exit(EXIT_SUCCESS);
    }

    fn exit_failure(&self) -> ! {
        self.exit(EXIT_FAILURE);
    }
}

#[cfg(target_arch = "loongarch64")]
use crate::config::{POWEROFF_BASE, POWEROFF_VALUE};

#[cfg(target_arch = "loongarch64")]
/// LoongArch QEMU ACPI poweroff (same [`QEMUExit`] API as RISC-V).
pub struct LoongArch64;

#[cfg(target_arch = "loongarch64")]
impl LoongArch64 {
    /// Create an instance.
    pub const fn new() -> Self {
        LoongArch64
    }
}

#[cfg(target_arch = "loongarch64")]
impl QEMUExit for LoongArch64 {
    fn exit(&self, _code: u32) -> ! {
        // LoongArch virt uses ACPI GED poweroff; no sifive_test magic codes.
        unsafe {
            (POWEROFF_BASE as *mut u8).write_volatile(POWEROFF_VALUE);
            loop {
                asm!("idle 0", options(nomem, nostack));
            }
        }
    }

    fn exit_success(&self) -> ! {
        self.exit(EXIT_SUCCESS);
    }

    fn exit_failure(&self) -> ! {
        self.exit(1);
    }
}

#[cfg(target_arch = "riscv64")]
const VIRT_TEST: u64 = 0x100000;

#[cfg(target_arch = "riscv64")]
/// Global QEMU exit handle used when initproc terminates.
pub const QEMU_EXIT_HANDLE: RISCV64 = RISCV64::new(VIRT_TEST);

#[cfg(target_arch = "loongarch64")]
/// Global QEMU exit handle used when initproc terminates.
pub const QEMU_EXIT_HANDLE: LoongArch64 = LoongArch64::new();
