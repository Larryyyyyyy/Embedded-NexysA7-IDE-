//! device drivers

#[cfg(target_arch = "loongarch64")]
pub mod virtio;

pub mod block;
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub mod net;

pub use block::EXT4_FS;
