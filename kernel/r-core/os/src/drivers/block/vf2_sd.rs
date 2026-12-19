//! VisionFive 2 SD-card block device.

use crate::config::CLOCK_FREQ;
use lwext4_rust::KernelDevOp;
use riscv::register::time;
use visionfive2_sd::{SDIo, SleepOps, Vf2SdDriver};

const SDIO_BASE: usize = 0x1602_0000;
const SECTOR_SIZE: usize = 512;

struct Vf2SdIo;

impl SDIo for Vf2SdIo {
    fn read_reg_at(&self, offset: usize) -> u32 {
        unsafe { ((SDIO_BASE + offset) as *const u32).read_volatile() }
    }

    fn write_reg_at(&mut self, offset: usize, value: u32) {
        unsafe { ((SDIO_BASE + offset) as *mut u32).write_volatile(value) }
    }

    fn read_data_at(&self, offset: usize) -> u64 {
        unsafe { ((SDIO_BASE + offset) as *const u64).read_volatile() }
    }

    fn write_data_at(&mut self, offset: usize, value: u64) {
        unsafe { ((SDIO_BASE + offset) as *mut u64).write_volatile(value) }
    }
}

struct Vf2Sleep;

impl SleepOps for Vf2Sleep {
    fn sleep_ms(milliseconds: usize) {
        let start = time::read();
        let ticks = milliseconds.saturating_mul(CLOCK_FREQ) / 1000;
        while time::read().wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
    }

    fn sleep_ms_until(milliseconds: usize, mut predicate: impl FnMut() -> bool) {
        let start = time::read();
        let ticks = milliseconds.saturating_mul(CLOCK_FREQ) / 1000;
        while time::read().wrapping_sub(start) < ticks {
            if predicate() {
                return;
            }
            core::hint::spin_loop();
        }
    }
}

/// SD-card backend used by lwext4 on VisionFive 2.
pub struct Vf2SdBlock {
    driver: Vf2SdDriver<Vf2SdIo, Vf2Sleep>,
    offset: usize,
    capacity_bytes: usize,
}

impl Vf2SdBlock {
    /// Initialize the controller and attached SD card.
    pub fn new() -> Self {
        let mut driver = Vf2SdDriver::new(Vf2SdIo);
        driver.init();
        let capacity_bytes = usize::try_from(driver.capacity_sectors())
            .ok()
            .and_then(|sectors| sectors.checked_mul(SECTOR_SIZE))
            .expect("SD card capacity does not fit usize");
        Self {
            driver,
            offset: 0,
            capacity_bytes,
        }
    }

    fn validate_transfer(&self, len: usize) -> Result<(), i32> {
        let offset = self.offset;
        if offset % SECTOR_SIZE != 0 || len % SECTOR_SIZE != 0 {
            return Err(-1);
        }
        let end = offset.checked_add(len).ok_or(-1)?;
        if end > self.capacity_bytes {
            return Err(-1);
        }
        Ok(())
    }
}

impl KernelDevOp for Vf2SdBlock {
    type DevType = Self;

    fn write(device: &mut Self, buffer: &[u8]) -> Result<usize, i32> {
        device.validate_transfer(buffer.len())?;
        let first_sector = device.offset / SECTOR_SIZE;
        for (index, sector) in buffer.chunks_exact(SECTOR_SIZE).enumerate() {
            device
                .driver
                .write_block(first_sector + index, sector)
                .map_err(|_| -1)?;
        }
        device.offset += buffer.len();
        Ok(buffer.len())
    }

    fn read(device: &mut Self, buffer: &mut [u8]) -> Result<usize, i32> {
        device.validate_transfer(buffer.len())?;
        let first_sector = device.offset / SECTOR_SIZE;
        for (index, sector) in buffer.chunks_exact_mut(SECTOR_SIZE).enumerate() {
            device
                .driver
                .read_block(first_sector + index, sector)
                .map_err(|_| -1)?;
        }
        device.offset += buffer.len();
        Ok(buffer.len())
    }

    fn seek(device: &mut Self, offset: i64, whence: i32) -> Result<i64, i32> {
        let base = match whence {
            0 => 0,
            1 => device.offset as i64,
            2 => device.capacity_bytes as i64,
            _ => return Err(-1),
        };
        let next = base.checked_add(offset).ok_or(-1)?;
        if !(0..=device.capacity_bytes as i64).contains(&next) {
            return Err(-1);
        }
        device.offset = next as usize;
        Ok(next)
    }

    fn flush(_device: &mut Self) -> Result<usize, i32> {
        Ok(0)
    }
}
