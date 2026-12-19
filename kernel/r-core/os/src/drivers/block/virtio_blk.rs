use core::ptr::NonNull;

use lwext4_rust::KernelDevOp;
use virtio_drivers_la::device::blk::VirtIOBlk;
use crate::mm::{
    frame_alloc_contiguous, kernel_token,
    FrameTracker, PageTable, VirtAddr,
};
use alloc::vec::Vec;
use lazy_static::*;
use virtio_drivers_la::transport::mmio::{MmioTransport, VirtIOHeader};
use virtio_drivers_la::{BufferDirection, Hal};

#[allow(unused)]
const VIRTIO0: usize = 0x10001000;
/// VirtIOBlock device driver strcuture for virtio_blk device
// pub struct VirtIOBlock(UPSafeCell<VirtIOBlk<'static, VirtioHal>>);
pub struct VirtIOBlock {
    /// 加锁
    pub inner: spin::Mutex<VirtIOBlockInner>,
}

pub struct VirtIOBlockInner {
    pub device: VirtIOBlk<VirtioHal, MmioTransport>,
    pub offset: usize,
}

lazy_static! {
    /// The global io data queue for virtio_blk device
    static ref QUEUE_FRAMES: spin::Mutex<Vec<(usize, FrameTracker)>> = spin::Mutex::new(Vec::new());
}

impl KernelDevOp for VirtIOBlock {
    type DevType = VirtIOBlock;
    
    fn read(dev: &mut Self::DevType, buf: &mut [u8]) -> Result<usize, i32> {
        let mut inner = dev.inner.lock();
        let sector_id = inner.offset / 512;
        inner.device
            .read_blocks(sector_id, buf)
            .map_err(|_| -1)?;
        Ok(buf.len())
    }

    fn write(dev: &mut Self::DevType, buf: &[u8]) -> Result<usize, i32> {
        let mut inner = dev.inner.lock();
        let sector_id = inner.offset / 512;
        inner.device
            .write_blocks(sector_id, buf)
            .map_err(|_| -1)?;
        Ok(buf.len())
    }
    
    fn seek(dev: &mut Self::DevType, off: i64, whence: i32) -> Result<i64, i32> {
        let mut inner = dev.inner.lock();
        let capacity: i64 = (inner.device.capacity() * 512) as i64;
        match whence {
            0 => inner.offset = off as usize,
            1 => inner.offset = (inner.offset as i64 + off) as usize,
            2 => inner.offset = (capacity + off) as usize,
            _ => return Err(-1),
        }
        Ok(inner.offset as i64)
    }
    
    fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {
        Ok(0)
    }
}

impl VirtIOBlock {
    #[allow(unused)]
    /// Create a new VirtIOBlock driver with VIRTIO0 base_addr for virtio_blk device
    pub fn new() -> Self {
        unsafe {
            let header = NonNull::new(VIRTIO0 as *mut VirtIOHeader).unwrap();
            let transport = MmioTransport::new(header)
                .expect("Failed to create MmioTransport for RISC-V");
            Self {
                inner: spin::Mutex::new(
                    VirtIOBlockInner {
                        device: 
                            VirtIOBlk::<VirtioHal, MmioTransport>::new(transport)
                                .expect("VirtIOBlk init failed"),
                        offset: 0,
                    }
                )
            }
        }
    }
}

pub struct VirtioHal;

unsafe impl Hal for VirtioHal {
    /// allocate memory for virtio_blk device's io data queue
    fn dma_alloc(pages: usize, _direction: BufferDirection) -> (usize, NonNull<u8>) {
        let trackers = frame_alloc_contiguous(pages).expect("virtio dma_alloc: out of frames");
        let ppn_base = trackers.first().unwrap().ppn;
        let pa = ppn_base.0 << 12;
        let mut queue = QUEUE_FRAMES.lock();
        for tracker in trackers {
            queue.push((pa, tracker)); 
        }
        (
            pa,
            NonNull::new(pa as *mut u8).unwrap(),
        )
    }
    /// free memory for virtio_blk device's io data queue
    unsafe fn dma_dealloc(paddr: usize, _vaddr: NonNull<u8>, _pages: usize) -> i32 {
        let mut queue = QUEUE_FRAMES.lock();
        queue.retain(|(pa, _)| *pa != paddr);
        0
    }
    
    unsafe fn mmio_phys_to_virt(paddr: usize, _size: usize) -> NonNull<u8> {
        NonNull::new(paddr as *mut u8).unwrap()
    }
    
    unsafe fn share(buffer: NonNull<[u8]>, _direction: virtio_drivers_la::BufferDirection) -> usize {
        let vaddr = buffer.as_ptr() as *mut u8 as usize;
        PageTable::from_token(kernel_token())
            .translate_va(VirtAddr::from(vaddr))
            .unwrap()
            .0
    }
    
    unsafe fn unshare(_paddr: virtio_drivers_la::PhysAddr, _buffer: NonNull<[u8]>, _direction: virtio_drivers_la::BufferDirection) {
    }
}
