//! VirtIO block driver over PCI (LoongArch QEMU virtio-blk-pci).

use crate::drivers::virtio::VirtioHal;
use crate::sync::UPSafeCell;
use lwext4_rust::KernelDevOp;
use spin::Mutex;
use virtio_drivers::device::blk::VirtIOBlk;
use virtio_drivers::transport::pci::bus::{
    BarInfo, Cam, Command, MemoryBarType, PciRoot,
};
use virtio_drivers::transport::pci::{virtio_device_type, PciTransport};
use virtio_drivers::transport::DeviceType;

use crate::config::DMW1_CACHE_BASE;

const ECAM_BASE: usize = 0x2000_0000 | DMW1_CACHE_BASE;
const VIRT_PCI_BASE: usize = 0x4000_0000;
const VIRT_PCI_SIZE: usize = 0x0002_0000;

pub struct VirtIOBlock {
    pub device: UPSafeCell<VirtIOBlk<VirtioHal, PciTransport>>,
    pub offset: Mutex<usize>,
}

impl KernelDevOp for VirtIOBlock {
    type DevType = VirtIOBlock;

    fn read(dev: &mut Self::DevType, buf: &mut [u8]) -> Result<usize, i32> {
        let sector_id;
        {
            let offset = dev.offset.lock();
            sector_id = *offset / 512;
        }
        match dev.device.exclusive_access().read_blocks(sector_id, buf) {
            Ok(_) => {}
            Err(e) => panic!("PCI-VirtIOBlk read IoError: sector_id={} code={:?}", sector_id, e),
        }
        Ok(buf.len())
    }

    fn write(dev: &mut Self::DevType, buf: &[u8]) -> Result<usize, i32> {
        let sector_id;
        {
            let offset = dev.offset.lock();
            sector_id = *offset / 512;
        }
        match dev.device.exclusive_access().write_blocks(sector_id, buf) {
            Ok(_) => {}
            Err(e) => panic!("PCI-VirtIOBlk write IoError: sector_id={} code={:?}", sector_id, e),
        }
        Ok(buf.len())
    }

    fn seek(dev: &mut Self::DevType, off: i64, whence: i32) -> Result<i64, i32> {
        let capacity: i64 = {
            let device = dev.device.exclusive_access();
            (device.capacity() * 512) as i64
        };
        let new_offset;
        {
            let mut offset = dev.offset.lock();
            match whence {
                0 => *offset = off as usize,
                1 => *offset = (*offset as i64 + off) as usize,
                2 => *offset = (capacity + off) as usize,
                _ => return Err(-1),
            }
            new_offset = *offset;
        }
        Ok(new_offset as i64)
    }

    fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {
        Ok(0)
    }
}

struct PciRangeAllocator {
    end: usize,
    current: usize,
}

impl PciRangeAllocator {
    const fn new(pci_base: usize, pci_size: usize) -> Self {
        Self {
            end: pci_base + pci_size,
            current: pci_base,
        }
    }

    fn alloc_pci_mem(&mut self, size: usize) -> Option<usize> {
        if !size.is_power_of_two() {
            return None;
        }
        let ret = align_up(self.current, size);
        if ret + size > self.end {
            return None;
        }
        self.current = ret + size;
        Some(ret)
    }
}

const fn align_up(addr: usize, align: usize) -> usize {
    (addr + align - 1) & !(align - 1)
}

fn enumerate_pci() -> Option<PciTransport> {
    let mmconfig_base = ECAM_BASE as *mut u8;
    let mut pci_root = unsafe { PciRoot::new(mmconfig_base, Cam::Ecam) };
    let mut transport = None;

    for (device_function, info) in pci_root.enumerate_bus(0) {
        let Some(virtio_type) = virtio_device_type(&info) else {
            continue;
        };
        if virtio_type != DeviceType::Block {
            continue;
        }

        let mut pci_range_allocator = PciRangeAllocator::new(VIRT_PCI_BASE, VIRT_PCI_SIZE);
        let mut bar_index = 0;
        while bar_index < 6 {
            let bar_info = pci_root.bar_info(device_function, bar_index).unwrap();
            if let BarInfo::Memory {
                address_type,
                address,
                size,
                ..
            } = bar_info
            {
                if address == 0 && size != 0 {
                    let alloc_addr = pci_range_allocator
                        .alloc_pci_mem(size as usize)
                        .expect("PCI BAR alloc failed");
                    match address_type {
                        MemoryBarType::Width64 => {
                            pci_root.set_bar_64(device_function, bar_index, alloc_addr as u64);
                        }
                        MemoryBarType::Width32 => {
                            pci_root.set_bar_32(device_function, bar_index, alloc_addr as u32);
                        }
                        _ => {}
                    }
                }
            }
            bar_index += 1;
            if bar_info.takes_two_entries() {
                bar_index += 1;
            }
        }

        pci_root.set_command(
            device_function,
            Command::IO_SPACE | Command::MEMORY_SPACE | Command::BUS_MASTER,
        );

        transport = Some(
            PciTransport::new::<VirtioHal>(&mut pci_root, device_function)
                .expect("PciTransport::new failed"),
        );
        break;
    }

    transport
}

impl VirtIOBlock {
    pub fn new() -> Self {
        info!("[virtio-blk] probing PCI virtio block device");
        unsafe {
            Self {
                device: UPSafeCell::new(
                    VirtIOBlk::<VirtioHal, PciTransport>::new(enumerate_pci().unwrap())
                        .expect("VirtIOBlk init failed"),
                ),
                offset: Mutex::new(0),
            }
        }
    }
}
