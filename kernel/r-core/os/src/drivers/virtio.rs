//! VirtIO HAL for loongarch64 (virtio-drivers 0.7 API).

use crate::config::{dmw_to_phys, DMW1_CACHE_BASE};
use crate::mm::{frame_alloc_contiguous, frame_dealloc, FrameTracker, PhysPageNum, StepByOne};
use crate::sync::SpinLock;
use alloc::vec::Vec;
use core::ptr::NonNull;
use lazy_static::*;
use virtio_drivers::{BufferDirection, Hal};

lazy_static! {
    static ref QUEUE_FRAMES: SpinLock<Vec<FrameTracker>> =
        SpinLock::new(Vec::new());
}

/// Hardware abstraction for virtio-drivers on LoongArch (DMW + contiguous DMA pages).
pub struct VirtioHal;

unsafe impl Hal for VirtioHal {
    fn dma_alloc(pages: usize, _direction: BufferDirection) -> (usize, NonNull<u8>) {
        let trackers = frame_alloc_contiguous(pages).expect("virtio dma_alloc: out of frames");
        let ppn_base = trackers.first().unwrap().ppn;
        QUEUE_FRAMES.lock().extend(trackers);
        let pa = ppn_base.0 << 12;
        (
            pa,
            NonNull::new((pa | DMW1_CACHE_BASE) as *mut u8).unwrap(),
        )
    }

    unsafe fn dma_dealloc(paddr: usize, _vaddr: NonNull<u8>, pages: usize) -> i32 {
        let mut ppn_base = PhysPageNum(paddr >> 12);
        for _ in 0..pages {
            frame_dealloc(ppn_base);
            ppn_base.step();
        }
        0
    }

    unsafe fn mmio_phys_to_virt(paddr: usize, _size: usize) -> NonNull<u8> {
        NonNull::new((paddr | DMW1_CACHE_BASE) as *mut u8).unwrap()
    }

    unsafe fn share(buffer: NonNull<[u8]>, _direction: BufferDirection) -> usize {
        dmw_to_phys(buffer.as_ptr() as *const u8 as usize)
    }

    unsafe fn unshare(_paddr: usize, _buffer: NonNull<[u8]>, _direction: BufferDirection) {
        // Identity-mapped DMW; nothing to undo.
    }
}
