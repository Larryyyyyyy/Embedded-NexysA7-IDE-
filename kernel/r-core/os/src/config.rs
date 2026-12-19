//! Constants in the kernel

#[allow(unused)]

/// user app's stack size
pub const USER_STACK_SIZE: usize = PAGE_SIZE * 1024;
/// user app's heap size
pub const USER_HEAP_SIZE: usize = PAGE_SIZE * 1024 * 512;
/// kernel stack size
pub const KERNEL_STACK_SIZE: usize = PAGE_SIZE * 32;

/// kernel heap size (`.bss` `HEAP_SPACE`)
#[cfg(target_arch = "riscv64")]
pub const KERNEL_HEAP_SIZE: usize = 0x800_0000; // 128 MiB
/// kernel heap size (`.bss` `HEAP_SPACE`; also backs LoongArch kernel stacks)
#[cfg(target_arch = "loongarch64")]
pub const KERNEL_HEAP_SIZE: usize = 0x1800_0000; // 384 MiB
/// physical memory end address (RISC-V QEMU virt), 2 GiB with `-m 2G`
#[cfg(target_arch = "riscv64")]
pub const DEFAULT_MEMORY_END: usize = 0x3_8000_0000;

/// FDT RAM exclusive upper bound at or below this boots 初赛 `initproc-chu`; otherwise 决赛 `initproc`.
///
/// Loongson 2k1000 high RAM base `0x9000_0000` + 1 GiB (`0x4000_0000`) = `0xD000_0000`.
/// RISC-V virt 1 GiB ends at `0xC000_0000`, still within this cap.
pub const PRELIMINARY_INITPROC_RAM_END: usize = 0xD000_0000;

/// Start of the low RAM region (inclusive).
#[cfg(target_arch = "loongarch64")]
pub const MEMORY_LOW_START: usize = 0x0000_0000;
/// End of the low RAM region (exclusive), 256 MiB.
#[cfg(target_arch = "loongarch64")]
pub const DEFAULT_MEMORY_LOW_END: usize = 0x1000_0000;
/// Start of the unmapped hole between low and high RAM (inclusive).
#[cfg(target_arch = "loongarch64")]
pub const MEMORY_HOLE_START: usize = 0x1000_0000;
/// End of the unmapped hole (exclusive).
#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
pub const MEMORY_HOLE_END: usize = 0x8000_0000;
///
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
pub const MEMORY_HOLE_END: usize = 0x9000_0000;
/// Start of the high RAM region (inclusive).
#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
pub const MEMORY_HIGH_START: usize = 0x8000_0000;
///
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
pub const MEMORY_HIGH_START: usize = 0x9000_0000;
/// End of the high RAM region (exclusive).
///
/// LoongArch virt has a fixed hole at [0x1000_0000, 0x8000_0000). To match the
/// usable RAM provided by RISC-V's `MEMORY_END = 0x3_8000_0000`, the high
/// region should end at:
///
/// low usable  = 0x1000_0000
/// high usable = 0x3_0000_0000 - 0x1000_0000 = 0x2F_0000_0000
/// high end    = 0x8000_0000 + 0x2F_0000_0000 = 0x3_7000_0000
#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
pub const DEFAULT_MEMORY_HIGH_END: usize = 0x3_7000_0000;
///
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
pub const DEFAULT_MEMORY_HIGH_END: usize = 0x1_0000_0000;

/// Start of the anonymous/file-backed mmap search window.
pub const USER_MMAP_BASE: usize = 0x4000_0000;
/// End of the mmap search window.
#[cfg(target_arch = "riscv64")]
pub const USER_MMAP_END: usize = 0x30_0000_0000;
/// LoongArch user VA space is not constrained by the physical memory hole, so
/// keep a separate, explicit ceiling for mmap layout.
#[cfg(target_arch = "loongarch64")]
pub const USER_MMAP_END: usize = 0x40_0000_0000;

/// page size : 4KB
pub const PAGE_SIZE: usize = 0x1000;
/// page size bits: 12
pub const PAGE_SIZE_BITS: usize = 0xc;
/// the virtual addr of trapoline
pub const TRAMPOLINE: usize = usize::MAX - PAGE_SIZE + 1;
/// the virtual addr of trap context
pub const TRAP_CONTEXT_BASE: usize = TRAMPOLINE - PAGE_SIZE;
/// Logging buffer size
pub const LOG_BUFFER_SIZE: usize = PAGE_SIZE * 4;

/// LoongArch QEMU virt 16550 UART physical base (`hw/loongarch/virt.c`).
#[cfg(all(target_arch = "loongarch64", board = "qemu"))]
pub const UART_PHYS_BASE: usize = 0x1fe0_01e0;
/// For board 2k1000
#[cfg(all(target_arch = "loongarch64", board = "2k1000"))]
pub const UART_PHYS_BASE: usize = 0x1fe2_0000;

/// Uncached DMW virt prefix (must match `entry-la.asm` DMWIN0).
#[cfg(target_arch = "loongarch64")]
pub const DMW0_UNCACHE_BASE: usize = 0x8000_0000_0000_0000;

/// Cached DMW virt prefix (must match `entry-la.asm` DMWIN1).
#[cfg(target_arch = "loongarch64")]
pub const DMW1_CACHE_BASE: usize = 0x9000_0000_0000_0000;

/// UART MMIO address for early console: DMW0 uncache window + physical UART.
#[cfg(target_arch = "loongarch64")]
pub const UART_BASE: usize = DMW0_UNCACHE_BASE | UART_PHYS_BASE;

/// QEMU ACPI poweroff register (physical, `hw/loongarch` TCG tests).
#[cfg(target_arch = "loongarch64")]
pub const POWEROFF_PHYS_BASE: usize = 0x100e_001c;

/// Poweroff MMIO via DMW0 uncache window.
#[cfg(target_arch = "loongarch64")]
pub const POWEROFF_BASE: usize = DMW0_UNCACHE_BASE | POWEROFF_PHYS_BASE;

/// Value written to [`POWEROFF_BASE`] to shut down QEMU.
#[cfg(target_arch = "loongarch64")]
pub const POWEROFF_VALUE: u8 = 0x34;

/// Map a physical address into the cached DMW1 kernel window.
#[cfg(target_arch = "loongarch64")]
#[inline]
pub fn phys_to_cached_va(pa: usize) -> usize {
    DMW1_CACHE_BASE | pa
}

/// Convert a DMW window address to physical address.
#[cfg(target_arch = "loongarch64")]
#[inline]
pub fn dmw_to_phys(addr: usize) -> usize {
    if addr >= DMW1_CACHE_BASE {
        addr - DMW1_CACHE_BASE
    } else if addr >= DMW0_UNCACHE_BASE {
        addr - DMW0_UNCACHE_BASE
    } else {
        addr
    }
}

/// qemu board info
#[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
pub use crate::board::CLOCK_FREQ;
/// board timer frequency helper and MMIO regions
pub use crate::board::{clock_freq, MMIO};
