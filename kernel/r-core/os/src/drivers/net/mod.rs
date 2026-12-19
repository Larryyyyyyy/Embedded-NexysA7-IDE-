//! Network device drivers.

#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub mod axi_eth;
