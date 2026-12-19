//! SATA AHCI block driver for Loongson 2K1000.

use alloc::vec::Vec;
use lazy_static::lazy_static;
use lwext4_rust::KernelDevOp;
use spin::Mutex;

use crate::config::{phys_to_cached_va, DMW0_UNCACHE_BASE, PAGE_SIZE};
use crate::mm::{frame_alloc_contiguous, FrameTracker};
use crate::sync::SpinLock;
use isomorphic_drivers::block::ahci::{AHCI, BLOCK_SIZE};
use isomorphic_drivers::provider;

const LS2K1000_PCI_CFG_BASE: usize = DMW0_UNCACHE_BASE | 0xfe_0000_0000;
const LS2K1000_PCI_MMIO_BASE: usize = 0x6000_0000;
const LS2K1000_PCI_MMIO_SIZE: usize = 0x2000_0000;
const LS2K1000_SATA_DEVICE: usize = 8;
const LS2K1000_SATA_FUNCTION: usize = 0;

const PCI_COMMAND: usize = 0x04;
const PCI_CLASS_REVISION: usize = 0x08;
const PCI_BAR0_LOW: usize = 0x10;
const PCI_BAR0_HIGH: usize = 0x14;
const PCI_COMMAND_MEMORY_SPACE: u16 = 1 << 1;
const PCI_COMMAND_BUS_MASTER: u16 = 1 << 2;
const PCI_BAR_IO_SPACE: u32 = 1;
const PCI_BAR_MEMORY_TYPE_MASK: u32 = 0x6;
const PCI_BAR_MEMORY_TYPE_64: u32 = 0x4;

const AHCI_CLASS: u8 = 0x01;
const AHCI_SUBCLASS: u8 = 0x06;
const AHCI_PROG_IF: u8 = 0x01;
const AHCI_MMIO_SIZE: usize = 0x2000;
const AHCI_CAP: usize = 0x00;
const AHCI_GHC: usize = 0x04;
const AHCI_PI: usize = 0x0c;
const AHCI_VS: usize = 0x10;
const AHCI_PORT_BASE: usize = 0x100;
const AHCI_PORT_STRIDE: usize = 0x80;
const AHCI_PXCMD: usize = 0x18;
const AHCI_PXSIG: usize = 0x24;
const AHCI_PXSSTS: usize = 0x28;

/// SATA block device backed by the onboard AHCI controller.
pub struct SataBlock {
    inner: SpinLock<SataBlockInner>,
}

struct SataBlockInner {
    device: AHCI<Provider>,
    offset: usize,
}

struct PciRangeAllocator {
    current: usize,
    end: usize,
}

impl PciRangeAllocator {
    const fn new(base: usize, size: usize) -> Self {
        Self {
            current: base,
            end: base + size,
        }
    }

    fn alloc(&mut self, size: usize) -> Option<usize> {
        if size == 0 || !size.is_power_of_two() {
            return None;
        }
        let aligned = align_up(self.current, size);
        if aligned.checked_add(size)? > self.end {
            return None;
        }
        self.current = aligned + size;
        Some(aligned)
    }
}

const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

lazy_static! {
    static ref DMA_FRAMES: Mutex<Vec<(usize, Vec<FrameTracker>)>> = Mutex::new(Vec::new());
}

impl SataBlock {
    /// Probe PCI and initialize the onboard AHCI controller.
    pub fn new() -> Self {
        let device = probe_ahci().expect("AHCI controller initialization failed");
        let inner = SataBlockInner { device, offset: 0 };
        let lock = SpinLock::new(inner);
        let this = Self { inner: lock };
        this
    }
}

impl KernelDevOp for SataBlock {
    type DevType = SataBlock;

    fn read(dev: &mut Self::DevType, buf: &mut [u8]) -> Result<usize, i32> {
        let mut inner = dev.inner.lock();
        let mut done = 0usize;
        while done < buf.len() {
            let sector_id = inner.offset / BLOCK_SIZE;
            let sector_off = inner.offset % BLOCK_SIZE;
            let mut sector = [0u8; BLOCK_SIZE];
            let got = inner.device.read_block(sector_id, &mut sector);
            if got == 0 {
                break;
            }
            let copy_len = core::cmp::min(got.saturating_sub(sector_off), buf.len() - done);
            if copy_len == 0 {
                break;
            }
            buf[done..done + copy_len]
                .copy_from_slice(&sector[sector_off..sector_off + copy_len]);
            inner.offset += copy_len;
            done += copy_len;
        }
        Ok(done)
    }

    fn write(dev: &mut Self::DevType, buf: &[u8]) -> Result<usize, i32> {
        let mut inner = dev.inner.lock();
        let mut done = 0usize;
        while done < buf.len() {
            let sector_id = inner.offset / BLOCK_SIZE;
            let sector_off = inner.offset % BLOCK_SIZE;
            let copy_len = core::cmp::min(BLOCK_SIZE - sector_off, buf.len() - done);
            let mut sector = [0u8; BLOCK_SIZE];
            if sector_off != 0 || copy_len != BLOCK_SIZE {
                let _ = inner.device.read_block(sector_id, &mut sector);
            }
            sector[sector_off..sector_off + copy_len]
                .copy_from_slice(&buf[done..done + copy_len]);
            let written = inner.device.write_block(sector_id, &sector);
            if written != BLOCK_SIZE {
                break;
            }
            inner.offset += copy_len;
            done += copy_len;
        }
        Ok(done)
    }

    fn seek(dev: &mut Self::DevType, off: i64, whence: i32) -> Result<i64, i32> {
        let mut inner = dev.inner.lock();
        let new_offset = match whence {
            0 => off,
            1 => inner.offset as i64 + off,
            2 => inner.device.capacity_bytes() as i64 + off,
            _ => return Err(-1),
        };
        if new_offset < 0 {
            return Err(-1);
        }
        inner.offset = new_offset as usize;
        Ok(new_offset)
    }

    fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {
        Ok(0)
    }
}

struct Provider;

impl provider::Provider for Provider {
    const PAGE_SIZE: usize = PAGE_SIZE;

    fn alloc_dma(size: usize) -> (usize, usize) {
        let pages = (size + PAGE_SIZE - 1) / PAGE_SIZE;
        let trackers = frame_alloc_contiguous(pages).expect("ahci dma_alloc: out of frames");
        let ppn_base = trackers.first().expect("ahci dma_alloc: empty run").ppn;
        let pa = ppn_base.0 << 12;
        let va = phys_to_cached_va(pa);
        DMA_FRAMES.lock().push((va, trackers));
        (va, pa)
    }

    fn dealloc_dma(vaddr: usize, _size: usize) {
        let mut frames = DMA_FRAMES.lock();
        let Some(index) = frames.iter().position(|(va, _)| *va == vaddr) else {
            warn!("[sata] dma_dealloc for unknown vaddr={:#x}", vaddr);
            return;
        };
        frames.swap_remove(index);
    }
}

fn probe_ahci() -> Option<AHCI<Provider>> {
    let device = LS2K1000_SATA_DEVICE;
    let function = LS2K1000_SATA_FUNCTION;
    let id = pci_cfg_read32(device, function, 0);
    if id == u32::MAX {
        error!("[sata] D8:F0 is absent");
        return None;
    }

    let class_revision = pci_cfg_read32(device, function, PCI_CLASS_REVISION);
    let class = (class_revision >> 24) as u8;
    let subclass = (class_revision >> 16) as u8;
    let prog_if = (class_revision >> 8) as u8;
    error!(
        "[sata] D8:F0 id={:04x}:{:04x} class={:02x}:{:02x}:{:02x}",
        id as u16,
        (id >> 16) as u16,
        class,
        subclass,
        prog_if
    );
    if class != AHCI_CLASS || subclass != AHCI_SUBCLASS || prog_if != AHCI_PROG_IF {
        error!("[sata] D8:F0 is not an AHCI controller");
        return None;
    }

    let mut bar_allocator =
        PciRangeAllocator::new(LS2K1000_PCI_MMIO_BASE, LS2K1000_PCI_MMIO_SIZE);
    let mut bar_low = pci_cfg_read32(device, function, PCI_BAR0_LOW);
    if bar_low & PCI_BAR_IO_SPACE != 0 {
        error!("[sata] D8:F0 BAR0 is an I/O BAR: {:#x}", bar_low);
        return None;
    }

    let is_64bit = bar_low & PCI_BAR_MEMORY_TYPE_MASK == PCI_BAR_MEMORY_TYPE_64;
    let mut bar_high = if is_64bit {
        pci_cfg_read32(device, function, PCI_BAR0_HIGH)
    } else {
        0
    };
    let mut hba_phys = (((bar_high as u64) << 32) | ((bar_low & !0xf) as u64)) as usize;

    if hba_phys == 0 {
        hba_phys = bar_allocator.alloc(AHCI_MMIO_SIZE)?;
        bar_low = (hba_phys as u32) | (bar_low & 0xf);
        pci_cfg_write32(device, function, PCI_BAR0_LOW, bar_low);
        if is_64bit {
            bar_high = (hba_phys >> 32) as u32;
            pci_cfg_write32(device, function, PCI_BAR0_HIGH, bar_high);
        }
    }

    let command = pci_cfg_read16(device, function, PCI_COMMAND)
        | PCI_COMMAND_MEMORY_SPACE
        | PCI_COMMAND_BUS_MASTER;
    pci_cfg_write16(device, function, PCI_COMMAND, command);

    let hba_virt = DMW0_UNCACHE_BASE | hba_phys;
    error!(
        "[sata] D8:F0 BAR0={:#x}:{:#010x} phys={:#x} virt={:#x}",
        bar_high,
        bar_low,
        hba_phys,
        hba_virt
    );
    dump_ahci_regs(hba_virt);
    AHCI::new(hba_virt, AHCI_MMIO_SIZE)
}

fn dump_ahci_regs(hba: usize) {
    let cap = mmio_read32(hba + AHCI_CAP);
    let ghc = mmio_read32(hba + AHCI_GHC);
    let pi = mmio_read32(hba + AHCI_PI);
    let vs = mmio_read32(hba + AHCI_VS);
    error!(
        "[sata] ahci cap={:#x} ghc={:#x} pi={:#x} vs={:#x}",
        cap,
        ghc,
        pi,
        vs
    );

    let ports = ((cap & 0x1f) + 1) as usize;
    for port in 0..ports {
        if (pi & (1u32 << port)) == 0 {
            continue;
        }
        let base = hba + AHCI_PORT_BASE + port * AHCI_PORT_STRIDE;
        let cmd = mmio_read32(base + AHCI_PXCMD);
        let sig = mmio_read32(base + AHCI_PXSIG);
        let ssts = mmio_read32(base + AHCI_PXSSTS);
        error!(
            "[sata] port{} cmd={:#x} sig={:#x} ssts={:#x} det={} ipm={}",
            port,
            cmd,
            sig,
            ssts,
            ssts & 0xf,
            (ssts >> 8) & 0xf
        );
    }
}

fn mmio_read32(addr: usize) -> u32 {
    unsafe { (addr as *const u32).read_volatile() }
}

fn pci_cfg_addr(device: usize, function: usize, offset: usize) -> usize {
    assert!(device < 32);
    assert!(function < 8);
    LS2K1000_PCI_CFG_BASE | (device << 11) | (function << 8) | offset
}

fn pci_cfg_read16(device: usize, function: usize, offset: usize) -> u16 {
    unsafe { (pci_cfg_addr(device, function, offset) as *const u16).read_volatile() }
}

fn pci_cfg_read32(device: usize, function: usize, offset: usize) -> u32 {
    unsafe { (pci_cfg_addr(device, function, offset) as *const u32).read_volatile() }
}

fn pci_cfg_write16(device: usize, function: usize, offset: usize, value: u16) {
    unsafe {
        (pci_cfg_addr(device, function, offset) as *mut u16).write_volatile(value);
    }
}

fn pci_cfg_write32(device: usize, function: usize, offset: usize, value: u32) {
    unsafe {
        (pci_cfg_addr(device, function, offset) as *mut u32).write_volatile(value);
    }
}
