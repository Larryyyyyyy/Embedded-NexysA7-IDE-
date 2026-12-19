//! Block device adapter for `board-nexys` (`vivado-risc-v` AXI-SD + QEMU VirtIO fallback).

use super::axi_sd::{has_axi_sd_device, AxiSdBlock};
use super::virtio_blk::VirtIOBlock;
use core::ptr::NonNull;
use lwext4_rust::KernelDevOp;
use virtio_drivers_la::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers_la::transport::{DeviceType, Transport};

const VIRTIO0_ADDR: usize = 0x1000_1000;

fn has_virtio_block_device() -> bool {
    if !crate::board::has_virtio_mmio() {
        return false;
    }
    let Some(header) = NonNull::new(VIRTIO0_ADDR as *mut VirtIOHeader) else {
        return false;
    };
    matches!(
        unsafe { MmioTransport::new(header) },
        Ok(ref transport) if transport.device_type() == DeviceType::Block
    )
}

/// Probe whether a usable block device is present (AXI-SD on FPGA or `virtio,mmio` on QEMU).
pub fn has_block_device() -> bool {
    has_axi_sd_device() || has_virtio_block_device()
}

/// Block device backend for `board-nexys` (prefers real AXI-SD hardware, falls back to QEMU VirtIO).
pub enum NexysBlock {
    /// `vivado-risc-v` FPGA AXI SD card controller (`mmc0@60000000`).
    AxiSd(AxiSdBlock),
    /// QEMU `virtio,mmio` block disk (`-machine virt` verification).
    VirtIo(VirtIOBlock),
}

impl NexysBlock {
    /// Initialize the detected block backend (`AXI-SD` on FPGA or `VirtIO` on QEMU).
    pub fn new() -> Self {
        if has_axi_sd_device() {
            return Self::AxiSd(AxiSdBlock::new());
        }
        assert!(
            has_virtio_block_device(),
            "board-nexys: no AXI-SD or VirtIO block device available"
        );
        Self::VirtIo(VirtIOBlock::new())
    }
}

impl KernelDevOp for NexysBlock {
    type DevType = Self;

    fn write(dev: &mut Self::DevType, buf: &[u8]) -> Result<usize, i32> {
        match dev {
            Self::AxiSd(sd) => AxiSdBlock::write(sd, buf),
            Self::VirtIo(vio) => VirtIOBlock::write(vio, buf),
        }
    }

    fn read(dev: &mut Self::DevType, buf: &mut [u8]) -> Result<usize, i32> {
        match dev {
            Self::AxiSd(sd) => AxiSdBlock::read(sd, buf),
            Self::VirtIo(vio) => VirtIOBlock::read(vio, buf),
        }
    }

    fn seek(dev: &mut Self::DevType, off: i64, whence: i32) -> Result<i64, i32> {
        match dev {
            Self::AxiSd(sd) => AxiSdBlock::seek(sd, off, whence),
            Self::VirtIo(vio) => VirtIOBlock::seek(vio, off, whence),
        }
    }

    fn flush(dev: &mut Self::DevType) -> Result<usize, i32> {
        match dev {
            Self::AxiSd(sd) => AxiSdBlock::flush(sd),
            Self::VirtIo(vio) => VirtIOBlock::flush(vio),
        }
    }
}
