//! Polling DMA block driver for `vivado-risc-v` AXI SD card controller (`mmc0@60000000`).

use alloc::vec::Vec;
use core::hint::spin_loop;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use lazy_static::lazy_static;
use log::{debug, info, warn};
use lwext4_rust::KernelDevOp;
use spin::Mutex;

use crate::config::{PAGE_SIZE, PAGE_SIZE_BITS};
use crate::mm::{frame_alloc_contiguous, FrameTracker};
use crate::timer::get_time_ms;

/// Standard SD sector size in bytes.
const SECTOR_SIZE: usize = 512;
/// Two contiguous 4 KiB pages hold up to one 4 KiB ext4 block plus FIFO read-ahead guard room.
const BOUNCE_PAGES: usize = 2;
/// Maximum sectors transferred in one hardware DMA transaction (`4096 / 512 = 8`).
const MAX_SECTORS_PER_XFER: usize = PAGE_SIZE / SECTOR_SIZE;

const ERR_EIO: i32 = -5;
const ERR_EINVAL: i32 = -22;

// Register offsets from `vivado-risc-v/sdc/sd_defines.h`.
#[allow(dead_code)]
mod reg {
    pub const ARGUMENT: usize = 0x00;
    pub const COMMAND: usize = 0x04;
    pub const RESP0: usize = 0x08;
    pub const RESP1: usize = 0x0c;
    pub const RESP2: usize = 0x10;
    pub const RESP3: usize = 0x14;
    pub const DATA_TIMEOUT: usize = 0x18;
    pub const CONTROLLER: usize = 0x1c;
    pub const CMD_TIMEOUT: usize = 0x20;
    pub const CLOCK_D: usize = 0x24;
    pub const RESET: usize = 0x28;
    pub const VOLTAGE: usize = 0x2c;
    pub const CAPA: usize = 0x30;
    pub const CMD_ISR: usize = 0x34;
    pub const CMD_ISER: usize = 0x38;
    pub const DATA_ISR: usize = 0x3c;
    pub const DATA_ISER: usize = 0x40;
    pub const BLKSIZE: usize = 0x44;
    pub const BLKCNT: usize = 0x48;
    pub const CARD_DETECT: usize = 0x4c;
    pub const DMA_ADDR_LO: usize = 0x60;
    pub const DMA_ADDR_HI: usize = 0x64;
}

const CONTROLLER_SD_4BIT: u32 = 1 << 0;
const CAPA_SD_4BIT: u32 = 1 << 0;

// Interrupt status register bits (`sd_defines.h`).
const CMD_INT_CC: u32 = 1 << 0;
const CMD_INT_EI: u32 = 1 << 1;
const CMD_INT_CTE: u32 = 1 << 2;
const CMD_INT_CCRCE: u32 = 1 << 3;
const CMD_INT_CIE: u32 = 1 << 4;

const DATA_INT_CC: u32 = 1 << 0;
const DATA_INT_EI: u32 = 1 << 1;

// `REG_RESET` readback status bits (`axi_sdc_controller.v`).
const RESET_MASK_ALL_STROBES: u32 = 0x0f;
const RESET_BIT_CTRL_RST: u32 = 1 << 0;

// Command register layout (`sd_defines.h`).
const CMD_RESP_NONE: u32 = 0;
const CMD_RESP_48: u32 = 1;
const CMD_RESP_136: u32 = 2;
const CMD_BUSY_CHECK: u32 = 1 << 2;
const CMD_CRC_CHECK: u32 = 1 << 3;
const CMD_IDX_CHECK: u32 = 1 << 4;
const CMD_DATA_READ: u32 = 1 << 5;
const CMD_DATA_WRITE: u32 = 2 << 5;

const CMD_GO_IDLE_STATE: u32 = 0;
const CMD_ALL_SEND_CID: u32 = 2;
const CMD_SEND_RELATIVE_ADDR: u32 = 3;
const CMD_SET_BUS_WIDTH_APP: u32 = 6;
const CMD_SELECT_CARD: u32 = 7;
const CMD_SEND_IF_COND: u32 = 8;
const CMD_SEND_CSD: u32 = 9;
const CMD_STOP_TRANSMISSION: u32 = 12;
const CMD_SEND_STATUS: u32 = 13;
const CMD_SET_BLOCKLEN: u32 = 16;
const CMD_READ_SINGLE_BLOCK: u32 = 17;
const CMD_READ_MULTIPLE_BLOCK: u32 = 18;
const CMD_WRITE_BLOCK: u32 = 24;
const CMD_WRITE_MULTIPLE_BLOCK: u32 = 25;
const CMD_SD_SEND_OP_COND_APP: u32 = 41;
const CMD_APP_CMD: u32 = 55;

const INIT_CLOCK_HZ: usize = 400_000;
const PROBE_CMD_TIMEOUT_TICKS: u32 = 40_000; // ~100 ms @ 400 kHz
const RUN_CMD_TIMEOUT_TICKS: u32 = 0x00ff_ffff; // ~1.3 s @ 12.5 MHz
const RUN_DATA_TIMEOUT_TICKS: u32 = 0x03ff_ffff; // ~5.3 s @ 12.5 MHz
const SW_POLL_TIMEOUT_MS: usize = 3000;

#[inline]
const fn encode_cmd(
    index: u32,
    resp: u32,
    busy: bool,
    crc: bool,
    idx_check: bool,
    data_bits: u32,
) -> u32 {
    ((index & 0x3f) << 8)
        | (resp & 0x3)
        | (if busy { CMD_BUSY_CHECK } else { 0 })
        | (if crc { CMD_CRC_CHECK } else { 0 })
        | (if idx_check { CMD_IDX_CHECK } else { 0 })
        | data_bits
}

#[derive(Copy, Clone)]
enum DataDir {
    None,
    Read,
    Write,
}

struct AxiSdController {
    base: usize,
    dma_addr_bits: u32,
    rca: u32,
    high_capacity: bool,
    capacity_sectors: u64,
    clock_hz: usize,
    max_freq_hz: usize,
    bus_4bit: bool,
    bounce_frames: Vec<FrameTracker>,
}

// Physical MMIO address (`0x6000_0000`) and DMA bounce frames are identical across cores.
unsafe impl Send for AxiSdController {}

impl AxiSdController {
    #[inline]
    fn reg_read(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    #[inline]
    fn reg_write(&self, offset: usize, val: u32) {
        unsafe { write_volatile((self.base + offset) as *mut u32, val) }
    }

    #[inline]
    fn bounce_pa(&self) -> u64 {
        ((self.bounce_frames[0].ppn.0) << PAGE_SIZE_BITS) as u64
    }

    #[inline]
    fn bounce_bytes_mut(&mut self) -> &mut [u8] {
        self.bounce_frames[0].ppn.get_bytes_array()
    }

    #[inline]
    fn bounce_bytes(&self) -> &[u8] {
        self.bounce_frames[0].ppn.get_bytes_array()
    }

    fn spin_delay_ms(ms: usize) {
        let deadline = get_time_ms().saturating_add(ms.max(1));
        while get_time_ms() < deadline {
            spin_loop();
        }
    }

    fn wait_reset_mask(&self, mask: u32, target: u32, timeout_ms: usize) -> Result<(), &'static str> {
        let deadline = get_time_ms().saturating_add(timeout_ms);
        loop {
            if (self.reg_read(reg::RESET) & mask) == target {
                return Ok(());
            }
            if get_time_ms() >= deadline {
                return Err("reset strobe timeout");
            }
            spin_loop();
        }
    }

    fn compute_clock_div(clock_hz: usize, target_hz: usize) -> u32 {
        let two_target = target_hz.max(1).saturating_mul(2);
        let div = (clock_hz.saturating_add(two_target - 1) / two_target).saturating_sub(1);
        div.clamp(1, 255) as u32
    }

    fn soft_reset(&self, init_div: u32) -> Result<(), &'static str> {
        // Wait for any stale reset strobes, set safe init clock, then pulse `ctrl_rst`.
        let _ = self.wait_reset_mask(RESET_MASK_ALL_STROBES, 0, 50);
        self.reg_write(reg::CLOCK_D, init_div);
        self.reg_write(reg::RESET, 1);
        self.wait_reset_mask(RESET_BIT_CTRL_RST, RESET_BIT_CTRL_RST, 50)?;
        self.reg_write(reg::RESET, 0);
        self.wait_reset_mask(RESET_BIT_CTRL_RST, 0, 50)?;

        self.reg_write(reg::CMD_ISER, 0);
        self.reg_write(reg::DATA_ISER, 0);
        self.reg_write(reg::CARD_DETECT, 0);
        self.reg_write(reg::CONTROLLER, 0);
        self.reg_write(reg::BLKSIZE, (SECTOR_SIZE - 1) as u32);
        self.reg_write(reg::CMD_TIMEOUT, PROBE_CMD_TIMEOUT_TICKS);
        self.reg_write(reg::DATA_TIMEOUT, RUN_DATA_TIMEOUT_TICKS);

        self.reg_write(reg::CMD_ISR, 0);
        self.reg_write(reg::DATA_ISR, 0);
        self.wait_reset_mask(RESET_MASK_ALL_STROBES, 0, 50)?;
        Ok(())
    }

    fn send_cmd_raw(
        &self,
        cmd_reg: u32,
        arg: u32,
        dir: DataDir,
        sectors: usize,
    ) -> Result<[u32; 4], &'static str> {
        self.reg_write(reg::CMD_ISR, 0);
        if !matches!(dir, DataDir::None) {
            self.reg_write(reg::DATA_ISR, 0);
        }
        self.wait_reset_mask(RESET_MASK_ALL_STROBES, 0, 100)?;

        if !matches!(dir, DataDir::None) {
            let dma_pa = self.bounce_pa();
            self.reg_write(reg::BLKSIZE, (SECTOR_SIZE - 1) as u32);
            self.reg_write(reg::BLKCNT, (sectors - 1) as u32);
            self.reg_write(reg::DMA_ADDR_LO, dma_pa as u32);
            if self.dma_addr_bits > 32 {
                self.reg_write(reg::DMA_ADDR_HI, (dma_pa >> 32) as u32);
            }
        }

        fence(Ordering::SeqCst);
        self.reg_write(reg::COMMAND, cmd_reg);
        // Writing `argument` starts the command state machine (`axi_sdc_controller.v:392`).
        self.reg_write(reg::ARGUMENT, arg);

        let deadline = get_time_ms().saturating_add(SW_POLL_TIMEOUT_MS);
        let cmd_isr = loop {
            let isr = self.reg_read(reg::CMD_ISR);
            if isr != 0 {
                break isr;
            }
            if get_time_ms() >= deadline {
                self.reg_write(reg::CMD_ISR, 0);
                if !matches!(dir, DataDir::None) {
                    self.reg_write(reg::DATA_ISR, 0);
                }
                return Err("command hardware poll timeout");
            }
            spin_loop();
        };

        if (cmd_isr & CMD_INT_EI) != 0 || (cmd_isr & CMD_INT_CC) == 0 {
            self.reg_write(reg::CMD_ISR, 0);
            if !matches!(dir, DataDir::None) {
                self.reg_write(reg::DATA_ISR, 0);
            }
            if (cmd_isr & CMD_INT_CTE) != 0 {
                return Err("command timeout");
            }
            if (cmd_isr & CMD_INT_CCRCE) != 0 {
                return Err("command CRC error");
            }
            if (cmd_isr & CMD_INT_CIE) != 0 {
                return Err("command index error");
            }
            return Err("command error");
        }

        let resp = [
            self.reg_read(reg::RESP0),
            self.reg_read(reg::RESP1),
            self.reg_read(reg::RESP2),
            self.reg_read(reg::RESP3),
        ];

        if !matches!(dir, DataDir::None) {
            let data_isr = loop {
                let isr = self.reg_read(reg::DATA_ISR);
                if isr != 0 {
                    break isr;
                }
                if get_time_ms() >= deadline {
                    self.reg_write(reg::CMD_ISR, 0);
                    self.reg_write(reg::DATA_ISR, 0);
                    return Err("data hardware poll timeout");
                }
                spin_loop();
            };

            self.reg_write(reg::DATA_ISR, 0);
            self.reg_write(reg::CMD_ISR, 0);
            let _ = self.wait_reset_mask(RESET_MASK_ALL_STROBES, 0, 50);
            fence(Ordering::SeqCst);

            if (data_isr & DATA_INT_EI) != 0 || (data_isr & DATA_INT_CC) == 0 {
                return Err("SD data transfer error");
            }
        } else {
            self.reg_write(reg::CMD_ISR, 0);
        }

        Ok(resp)
    }

    fn cmd_r1(&self, index: u32, arg: u32, busy: bool) -> Result<u32, &'static str> {
        let cmd = encode_cmd(index, CMD_RESP_48, busy, true, true, 0);
        let resp = self.send_cmd_raw(cmd, arg, DataDir::None, 0)?;
        Ok(resp[0])
    }

    fn cmd_r3(&self, index: u32, arg: u32) -> Result<u32, &'static str> {
        // R3 OCR responses carry all-ones in command index and CRC fields.
        let cmd = encode_cmd(index, CMD_RESP_48, false, false, false, 0);
        let resp = self.send_cmd_raw(cmd, arg, DataDir::None, 0)?;
        Ok(resp[0])
    }

    fn cmd_r2(&self, index: u32, arg: u32) -> Result<[u32; 4], &'static str> {
        // R2 transmits 111111 in command index while CRC7 covers CSD/CID[127:8].
        let cmd = encode_cmd(index, CMD_RESP_136, false, true, false, 0);
        self.send_cmd_raw(cmd, arg, DataDir::None, 0)
    }

    fn acmd_r1(&self, app_cmd: u32, arg: u32) -> Result<u32, &'static str> {
        self.cmd_r1(CMD_APP_CMD, self.rca, false)?;
        self.cmd_r1(app_cmd, arg, false)
    }

    fn wait_card_ready(&self) -> Result<(), &'static str> {
        let deadline = get_time_ms().saturating_add(1500);
        loop {
            if let Ok(r1) = self.cmd_r1(CMD_SEND_STATUS, self.rca, true) {
                let state = (r1 >> 9) & 0x0f;
                let ready = (r1 & (1 << 8)) != 0;
                if state == 4 && ready {
                    return Ok(());
                }
            }
            if get_time_ms() >= deadline {
                return Err("card ready status timeout");
            }
            spin_loop();
        }
    }

    fn decode_csd_sectors(r: [u32; 4]) -> Result<u64, &'static str> {
        let csd_struct = (r[0] >> 30) & 0x3;
        match csd_struct {
            1 => {
                let c_size = (((r[1] & 0x3f) as u64) << 16) | (((r[2] >> 16) as u64) & 0xffff);
                Ok((c_size + 1) * 1024)
            }
            0 => {
                let read_bl_len = (r[1] >> 16) & 0xf;
                let c_size = (((r[1] & 0x3ff) << 2) | ((r[2] >> 30) & 0x3)) as u64;
                let c_size_mult = (r[2] >> 15) & 0x7;
                let bytes = (c_size + 1) << (c_size_mult + 2 + read_bl_len);
                Ok(bytes / SECTOR_SIZE as u64)
            }
            _ => Err("unsupported SD CSD structure"),
        }
    }

    fn probe_and_init(
        base: usize,
        clock_hz: usize,
        max_freq_hz: usize,
        preferred_width: usize,
    ) -> Result<Self, &'static str> {
        let bounce_frames = frame_alloc_contiguous(BOUNCE_PAGES)
            .ok_or("out of memory allocating AXI-SD bounce pages")?;
        if bounce_frames.len() < BOUNCE_PAGES || bounce_frames[1].ppn.0 != bounce_frames[0].ppn.0 + 1
        {
            return Err("non-contiguous AXI-SD bounce allocation");
        }

        let init_div = Self::compute_clock_div(clock_hz, INIT_CLOCK_HZ);
        let mut dev = Self {
            base,
            dma_addr_bits: 32,
            rca: 0,
            high_capacity: false,
            capacity_sectors: 0,
            clock_hz,
            max_freq_hz,
            bus_4bit: false,
            bounce_frames,
        };

        let capa = dev.reg_read(reg::CAPA);
        let dma_bits = (capa >> 8) & 0xff;
        if dma_bits >= 32 {
            dev.dma_addr_bits = dma_bits;
        }
        let dma_pa = dev.bounce_pa();
        if dev.dma_addr_bits < 64 && (dma_pa >> dev.dma_addr_bits) != 0 {
            return Err("bounce DMA address exceeds controller dma_addr_bits");
        }

        dev.soft_reset(init_div)?;
        Self::spin_delay_ms(3);

        // CMD0 resets the card from any prior BootROM state back to Idle + 1-bit bus.
        let cmd0 = encode_cmd(CMD_GO_IDLE_STATE, CMD_RESP_NONE, false, false, false, 0);
        dev.send_cmd_raw(cmd0, 0, DataDir::None, 0)?;
        Self::spin_delay_ms(2);

        // CMD8 distinguishes SD v2.0+ from SD v1.x or absent slot.
        let cmd8 = encode_cmd(CMD_SEND_IF_COND, CMD_RESP_48, false, true, true, 0);
        let sd_v2 = match dev.send_cmd_raw(cmd8, 0x0000_01AA, DataDir::None, 0) {
            Ok(resp) => {
                if (resp[0] & 0xfff) != 0x1AA {
                    return Err("CMD8 check pattern mismatch");
                }
                true
            }
            Err(_) => false,
        };

        // ACMD41 waits for card power-up initialization and reveals CCS (SDHC/SDXC).
        let acmd41_arg = if sd_v2 { 0x4030_0000 } else { 0x0030_0000 };
        let deadline = get_time_ms().saturating_add(1500);
        let mut first_attempt = true;
        let ocr = loop {
            if let Err(e) = dev.cmd_r1(CMD_APP_CMD, 0, false) {
                if first_attempt && !sd_v2 {
                    return Err("no SD card response (CMD8/CMD55 timed out)");
                }
                if get_time_ms() >= deadline {
                    return Err(e);
                }
                first_attempt = false;
                Self::spin_delay_ms(5);
                continue;
            }
            first_attempt = false;

            if let Ok(ocr) = dev.cmd_r3(CMD_SD_SEND_OP_COND_APP, acmd41_arg) {
                if (ocr & (1 << 31)) != 0 {
                    break ocr;
                }
            }
            if get_time_ms() >= deadline {
                return Err("ACMD41 card initialization timed out");
            }
            Self::spin_delay_ms(5);
        };
        dev.high_capacity = sd_v2 && (ocr & (1 << 30)) != 0;

        // CMD2 -> CMD3 -> CMD9 (Stand-by state) -> CMD7 (Transfer state).
        let _cid = dev.cmd_r2(CMD_ALL_SEND_CID, 0)?;
        let r6 = dev.cmd_r1(CMD_SEND_RELATIVE_ADDR, 0, false)?;
        dev.rca = r6 & 0xffff_0000;

        let csd = dev.cmd_r2(CMD_SEND_CSD, dev.rca)?;
        dev.capacity_sectors = Self::decode_csd_sectors(csd)?;
        if dev.capacity_sectors == 0 {
            return Err("SD card reported zero sectors");
        }

        dev.cmd_r1(CMD_SELECT_CARD, dev.rca, true)?;
        dev.cmd_r1(CMD_SET_BLOCKLEN, SECTOR_SIZE as u32, false)?;

        // Enable 4-bit bus if both controller and board FDT allow it.
        if preferred_width >= 4 && (capa & CAPA_SD_4BIT) != 0 {
            if dev.acmd_r1(CMD_SET_BUS_WIDTH_APP, 2).is_ok() {
                dev.reg_write(reg::CONTROLLER, CONTROLLER_SD_4BIT);
                dev.bus_4bit = true;
            }
        }

        // Raise clock to FDT target speed (`12.5 MHz` default on Nexys A7) and bump timeouts.
        let run_div = Self::compute_clock_div(dev.clock_hz, dev.max_freq_hz);
        dev.reg_write(reg::CLOCK_D, run_div);
        dev.reg_write(reg::CMD_TIMEOUT, RUN_CMD_TIMEOUT_TICKS);
        dev.reg_write(reg::DATA_TIMEOUT, RUN_DATA_TIMEOUT_TICKS);
        Self::spin_delay_ms(1);

        // Sanity-read MBR/sector 0 cleanly, falling back to 1-bit / half speed if a card balks.
        let mut mbr = [0u8; SECTOR_SIZE];
        if dev.read_sectors(0, &mut mbr).is_err() {
            if dev.bus_4bit && dev.acmd_r1(CMD_SET_BUS_WIDTH_APP, 0).is_ok() {
                dev.reg_write(reg::CONTROLLER, 0);
                dev.bus_4bit = false;
            }
            let safe_div = Self::compute_clock_div(dev.clock_hz, dev.max_freq_hz / 2);
            dev.reg_write(reg::CLOCK_D, safe_div);
            Self::spin_delay_ms(1);
            dev.read_sectors(0, &mut mbr)
                .map_err(|_| "AXI-SD sector 0 verification read failed")?;
        }

        let mib = (dev.capacity_sectors * SECTOR_SIZE as u64) >> 20;
        let active_div = dev.reg_read(reg::CLOCK_D) as usize;
        let actual_hz = dev.clock_hz / (2 * (active_div + 1));
        info!(
            "[axi-sd] initialized base={:#x} {} ({} sectors, {} MiB), {}-bit, clk={} Hz (div={}), mbr={:#04x}{:02x}",
            dev.base,
            if dev.high_capacity { "SDHC/SDXC" } else { "SDSC" },
            dev.capacity_sectors,
            mib,
            if dev.bus_4bit { 4 } else { 1 },
            actual_hz,
            active_div,
            mbr[511],
            mbr[510],
        );

        Ok(dev)
    }

    fn sd_addr(&self, lba: u64) -> Result<u32, i32> {
        let addr = if self.high_capacity {
            lba
        } else {
            lba.checked_mul(SECTOR_SIZE as u64).ok_or(ERR_EINVAL)?
        };
        u32::try_from(addr).map_err(|_| ERR_EINVAL)
    }

    fn issue_transfer(&mut self, lba: u64, sectors: usize, write: bool) -> Result<(), i32> {
        debug_assert!(sectors > 0 && sectors <= MAX_SECTORS_PER_XFER);
        let addr = self.sd_addr(lba)?;
        let (cmd_idx, data_bits) = match (sectors == 1, write) {
            (true, false) => (CMD_READ_SINGLE_BLOCK, CMD_DATA_READ),
            (false, false) => (CMD_READ_MULTIPLE_BLOCK, CMD_DATA_READ),
            (true, true) => (CMD_WRITE_BLOCK, CMD_DATA_WRITE),
            (false, true) => (CMD_WRITE_MULTIPLE_BLOCK, CMD_DATA_WRITE),
        };
        let cmd_reg = encode_cmd(cmd_idx, CMD_RESP_48, false, true, true, data_bits);
        let dir = if write {
            DataDir::Write
        } else {
            DataDir::Read
        };

        let xfer_res = self.send_cmd_raw(cmd_reg, addr, dir, sectors);
        if sectors > 1 {
            let stop_cmd = encode_cmd(CMD_STOP_TRANSMISSION, CMD_RESP_48, true, true, true, 0);
            if let Err(e) = self.send_cmd_raw(stop_cmd, 0, DataDir::None, 0) {
                debug!("[axi-sd] CMD12 after xfer at lba={}: {}", lba, e);
            }
        }
        if let Err(e) = xfer_res {
            warn!("[axi-sd] transfer failed (write={}, lba={}, cnt={}): {}", write, lba, sectors, e);
            return Err(ERR_EIO);
        }
        if write {
            self.wait_card_ready().map_err(|_| ERR_EIO)?;
        }
        Ok(())
    }

    fn read_sectors(&mut self, start_lba: u64, buf: &mut [u8]) -> Result<(), i32> {
        let total_sectors = buf.len() / SECTOR_SIZE;
        let mut done = 0usize;
        while done < total_sectors {
            let chunk = (total_sectors - done).min(MAX_SECTORS_PER_XFER);
            let bytes = chunk * SECTOR_SIZE;
            self.issue_transfer(start_lba + done as u64, chunk, false)?;
            let off = done * SECTOR_SIZE;
            buf[off..off + bytes].copy_from_slice(&self.bounce_bytes()[..bytes]);
            done += chunk;
        }
        Ok(())
    }

    fn write_sectors(&mut self, start_lba: u64, buf: &[u8]) -> Result<(), i32> {
        let total_sectors = buf.len() / SECTOR_SIZE;
        let mut done = 0usize;
        while done < total_sectors {
            let chunk = (total_sectors - done).min(MAX_SECTORS_PER_XFER);
            let bytes = chunk * SECTOR_SIZE;
            let off = done * SECTOR_SIZE;
            self.bounce_bytes_mut()[..bytes].copy_from_slice(&buf[off..off + bytes]);
            self.issue_transfer(start_lba + done as u64, chunk, true)?;
            done += chunk;
        }
        Ok(())
    }
}

lazy_static! {
    static ref AXI_SD_INNER: Option<Mutex<AxiSdController>> = {
        let Some((base, clock_hz, max_freq_hz, bus_width)) = crate::board::axi_sd_config() else {
            return None;
        };
        match AxiSdController::probe_and_init(base, clock_hz, max_freq_hz, bus_width) {
            Ok(ctrl) => Some(Mutex::new(ctrl)),
            Err(reason) => {
                warn!("[axi-sd] probe unavailable ({}); using fallback block/FakeFS path", reason);
                None
            }
        }
    };
}

/// Probe and initialize the Nexys A7 AXI-SD hardware controller once.
pub fn has_axi_sd_device() -> bool {
    if !crate::board::has_axi_sd() {
        return false;
    }
    AXI_SD_INNER.is_some()
}

/// `KernelDevOp` handle backed by the shared `AxiSdController`.
pub struct AxiSdBlock {
    offset: u64,
    capacity_bytes: u64,
}

impl AxiSdBlock {
    /// Construct a handle to the already-initialized AXI-SD card.
    pub fn new() -> Self {
        let capacity_sectors = AXI_SD_INNER
            .as_ref()
            .expect("AxiSdBlock::new called without initialized AXI-SD controller")
            .lock()
            .capacity_sectors;
        Self {
            offset: 0,
            capacity_bytes: capacity_sectors * SECTOR_SIZE as u64,
        }
    }
}

impl KernelDevOp for AxiSdBlock {
    type DevType = Self;

    fn write(dev: &mut Self::DevType, buf: &[u8]) -> Result<usize, i32> {
        if buf.is_empty() {
            return Ok(0);
        }
        if buf.len() % SECTOR_SIZE != 0 || dev.offset % SECTOR_SIZE as u64 != 0 {
            return Err(ERR_EINVAL);
        }
        let end = dev
            .offset
            .checked_add(buf.len() as u64)
            .ok_or(ERR_EINVAL)?;
        if end > dev.capacity_bytes {
            return Err(ERR_EINVAL);
        }
        let ctrl = AXI_SD_INNER.as_ref().ok_or(ERR_EIO)?;
        ctrl.lock()
            .write_sectors(dev.offset / SECTOR_SIZE as u64, buf)?;
        dev.offset = end;
        Ok(buf.len())
    }

    fn read(dev: &mut Self::DevType, buf: &mut [u8]) -> Result<usize, i32> {
        if buf.is_empty() {
            return Ok(0);
        }
        if buf.len() % SECTOR_SIZE != 0 || dev.offset % SECTOR_SIZE as u64 != 0 {
            return Err(ERR_EINVAL);
        }
        let end = dev
            .offset
            .checked_add(buf.len() as u64)
            .ok_or(ERR_EINVAL)?;
        if end > dev.capacity_bytes {
            return Err(ERR_EINVAL);
        }
        let ctrl = AXI_SD_INNER.as_ref().ok_or(ERR_EIO)?;
        ctrl.lock()
            .read_sectors(dev.offset / SECTOR_SIZE as u64, buf)?;
        dev.offset = end;
        Ok(buf.len())
    }

    fn seek(dev: &mut Self::DevType, off: i64, whence: i32) -> Result<i64, i32> {
        let new_offset = match whence {
            0 => off,
            1 => (dev.offset as i64).checked_add(off).ok_or(ERR_EINVAL)?,
            2 => (dev.capacity_bytes as i64)
                .checked_add(off)
                .ok_or(ERR_EINVAL)?,
            _ => return Err(ERR_EINVAL),
        };
        if new_offset < 0 || new_offset as u64 > dev.capacity_bytes {
            return Err(ERR_EINVAL);
        }
        dev.offset = new_offset as u64;
        Ok(new_offset)
    }

    fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {
        Ok(0)
    }
}
