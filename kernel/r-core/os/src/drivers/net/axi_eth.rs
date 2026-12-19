//! Polling DMA driver for the `vivado-risc-v` AXI Ethernet controller (`eth0@60020000`).
//!
//! Register layout and handshake follow `vivado-risc-v/ethernet/ethernet.v` and
//! `vivado-risc-v/patches/fpga-axi-eth.c`. Each ring slot uses a 2048-byte,
//! 4-byte-aligned buffer packed two per 4 KiB physical page so DMA never crosses
//! a 4 KiB boundary and requires no multi-page contiguous allocation.

use alloc::vec::Vec;
use core::hint::spin_loop;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::config::{PAGE_SIZE, PAGE_SIZE_BITS};
use crate::mm::{frame_alloc, FrameTracker};
use crate::timer::get_time_ms;

/// Maximum ring slots supported by `ethernet.v` (`pkt_ptr_bits <= 6`).
const MAX_RING_SIZE: usize = 64;
/// Buffer stride per descriptor slot (2 slots per 4 KiB page).
const SLOT_STRIDE: usize = PAGE_SIZE / 2;
/// Maximum byte length advertised to hardware RX DMA descriptors.
pub const RX_BUF_CAP: usize = 1536;
/// Minimum Ethernet frame length before FCS (RFC 894 / `ETH_ZLEN`).
const MIN_FRAME_LEN: usize = 60;
/// Maximum standard Ethernet frame length without FCS.
pub const MAX_FRAME_LEN: usize = 1518;

// Register offsets from `vivado-risc-v/ethernet/ethernet.v` and `fpga-axi-eth.c`.
#[allow(dead_code)]
mod reg {
    pub const MAC_STATUS: usize = 0x00;
    pub const NIC_STATUS: usize = 0x04;
    pub const INT_ENABLE: usize = 0x08;
    pub const INT_STATUS: usize = 0x0c;
    pub const RX_INP: usize = 0x10;
    pub const RX_OUT: usize = 0x14;
    pub const TX_INP: usize = 0x18;
    pub const TX_OUT: usize = 0x1c;
    pub const NIC_CONTROL: usize = 0x20;
    pub const MDIO_TX: usize = 0x24;
    pub const MDIO_RX: usize = 0x28;
    pub const CAPABILITY: usize = 0x2c;
    pub const RX_DESC_BASE: usize = 0x800;
    pub const TX_DESC_BASE: usize = 0xc00;
    pub const DESC_STRIDE: usize = 0x10;
    pub const DESC_ADDR: usize = 0x00;
    pub const DESC_SIZE: usize = 0x04;
    pub const DESC_DONE: usize = 0x08;
    pub const DESC_STATUS: usize = 0x0c;
}

const NIC_STATUS_RX_BUSY: u32 = 1 << 0;
const NIC_STATUS_TX_BUSY: u32 = 1 << 1;

const INT_STATUS_MDIO: u32 = 1 << 18;

const NIC_CONTROL_EN_RX: u32 = 1 << 0;
const NIC_CONTROL_EN_TX: u32 = 1 << 1;
const NIC_CONTROL_MDIO_RESET: u32 = 1 << 2;

const PKT_STATUS_BAD_FRAME: u32 = 1 << 0;
const PKT_STATUS_BUS_ERROR: u32 = 1 << 1;

// IEEE 802.3 standard MII PHY register indices.
const MII_BMCR: u8 = 0;
const MII_BMSR: u8 = 1;
const MII_PHYSID1: u8 = 2;
const MII_PHYSID2: u8 = 3;
const LAN8720_PSCSR: u8 = 31;

/// Snapshot of AXI Ethernet link and counter diagnostics.
#[derive(Clone, Copy, Debug)]
pub struct EthStatus {
    /// Controller MMIO base physical address.
    pub base: usize,
    /// Station MAC address.
    pub mac: [u8; 6],
    /// Ring descriptor count (`1 << pkt_ptr_bits`).
    pub ring_size: usize,
    /// Hardware DMA address width in bits.
    pub dma_addr_bits: u32,
    /// Detected MDIO PHY address, if present.
    pub phy_addr: Option<u8>,
    /// PHY ID1/ID2 tuple, if present.
    pub phy_id: (u16, u16),
    /// Whether PHY BMSR currently reports link up.
    pub link_up: bool,
    /// Negotiated link speed description in Mbps (0 if unknown/down).
    pub speed_mbps: u16,
    /// Whether full-duplex mode was detected.
    pub full_duplex: bool,
    /// Raw `NIC_STATUS` register value.
    pub nic_status: u32,
    /// Total valid frames received.
    pub rx_packets: u64,
    /// Total valid bytes received.
    pub rx_bytes: u64,
    /// Total bad/bus-error RX frames dropped.
    pub rx_errors: u64,
    /// Total frames submitted for TX.
    pub tx_packets: u64,
    /// Total bytes submitted for TX.
    pub tx_bytes: u64,
    /// Total TX drops (oversized or ring timeout).
    pub tx_drops: u64,
}

struct DmaSlot {
    page_idx: usize,
    page_off: usize,
    pa: u64,
}

/// Polling driver instance for `eth0@60020000`.
pub struct AxiEth {
    base: usize,
    mac: [u8; 6],
    ring_size: usize,
    ring_mask: usize,
    dma_addr_bits: u32,
    has_mdio: bool,
    phy_addr: Option<u8>,
    phy_id: (u16, u16),
    rx_inp: usize,
    rx_out: usize,
    tx_inp: usize,
    tx_out: usize,
    pages: Vec<FrameTracker>,
    rx_slots: Vec<DmaSlot>,
    tx_slots: Vec<DmaSlot>,
    rx_packets: u64,
    rx_bytes: u64,
    rx_errors: u64,
    tx_packets: u64,
    tx_bytes: u64,
    tx_drops: u64,
}

// Physical MMIO (`0x6002_0000`) and kernel-mapped DMA pages are globally valid.
unsafe impl Send for AxiEth {}

impl AxiEth {
    #[inline]
    fn reg_read(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.base + offset) as *const u32) }
    }

    #[inline]
    fn reg_write(&self, offset: usize, val: u32) {
        unsafe { write_volatile((self.base + offset) as *mut u32, val) }
    }

    #[inline]
    fn rx_desc_offset(idx: usize, field: usize) -> usize {
        reg::RX_DESC_BASE + idx * reg::DESC_STRIDE + field
    }

    #[inline]
    fn tx_desc_offset(idx: usize, field: usize) -> usize {
        reg::TX_DESC_BASE + idx * reg::DESC_STRIDE + field
    }

    fn spin_delay_ms(ms: usize) {
        let deadline = get_time_ms().saturating_add(ms.max(1));
        while get_time_ms() < deadline {
            spin_loop();
        }
    }

    fn slot_slice(&self, slot: &DmaSlot, len: usize) -> &[u8] {
        let bytes = self.pages[slot.page_idx].ppn.get_bytes_array();
        &bytes[slot.page_off..slot.page_off + len]
    }

    fn slot_slice_mut(&mut self, slot_page: usize, slot_off: usize, len: usize) -> &mut [u8] {
        let bytes = self.pages[slot_page].ppn.get_bytes_array();
        &mut bytes[slot_off..slot_off + len]
    }

    fn alloc_slots(
        pages: &mut Vec<FrameTracker>,
        count: usize,
        dma_addr_bits: u32,
    ) -> Result<Vec<DmaSlot>, &'static str> {
        let mut slots = Vec::with_capacity(count);
        let max_pa = if dma_addr_bits >= 64 {
            u64::MAX
        } else {
            1u64 << dma_addr_bits
        };
        let mut i = 0usize;
        while i < count {
            let page = frame_alloc().ok_or("out of memory allocating AXI-ETH DMA page")?;
            let page_pa = (page.ppn.0 as u64) << PAGE_SIZE_BITS;
            if page_pa.saturating_add(PAGE_SIZE as u64) > max_pa {
                return Err("AXI-ETH DMA page exceeds controller dma_addr_bits");
            }
            let page_idx = pages.len();
            pages.push(page);
            for slot_in_page in 0..2 {
                if i >= count {
                    break;
                }
                let page_off = slot_in_page * SLOT_STRIDE;
                slots.push(DmaSlot {
                    page_idx,
                    page_off,
                    pa: page_pa + page_off as u64,
                });
                i += 1;
            }
        }
        Ok(slots)
    }

    fn mdio_read(&self, addr: u8, regnum: u8) -> Option<u16> {
        if !self.has_mdio {
            return None;
        }
        let tx = (0x6u32 << 28) | (((addr & 0x1f) as u32) << 23) | (((regnum & 0x1f) as u32) << 18);
        self.reg_write(reg::MDIO_TX, tx);
        fence(Ordering::SeqCst);
        let deadline = get_time_ms().saturating_add(5);
        while (self.reg_read(reg::INT_STATUS) & INT_STATUS_MDIO) == 0 {
            if get_time_ms() >= deadline {
                return None;
            }
            spin_loop();
        }
        let rx = self.reg_read(reg::MDIO_RX);
        if (tx & 0xfffc_0000) != (rx & 0xfffc_0000) {
            return None;
        }
        Some((rx & 0xffff) as u16)
    }

    fn mdio_write(&self, addr: u8, regnum: u8, val: u16) -> bool {
        if !self.has_mdio {
            return false;
        }
        let tx = (0x5u32 << 28)
            | (((addr & 0x1f) as u32) << 23)
            | (((regnum & 0x1f) as u32) << 18)
            | (val as u32);
        self.reg_write(reg::MDIO_TX, tx);
        fence(Ordering::SeqCst);
        let deadline = get_time_ms().saturating_add(5);
        while (self.reg_read(reg::INT_STATUS) & INT_STATUS_MDIO) == 0 {
            if get_time_ms() >= deadline {
                return false;
            }
            spin_loop();
        }
        let rx = self.reg_read(reg::MDIO_RX);
        (tx & 0xfffc_ffff) == (rx & 0xfffc_ffff)
    }

    fn reset_and_probe_phy(&mut self) {
        if !self.has_mdio {
            return;
        }
        // Assert active-low external PHY reset (`mdio_reset = !mdio_reset_reg`).
        self.reg_write(reg::NIC_CONTROL, NIC_CONTROL_MDIO_RESET);
        Self::spin_delay_ms(15);
        // Release PHY reset and wait for LAN8720A oscillator & bootstrap.
        self.reg_write(reg::NIC_CONTROL, 0);
        Self::spin_delay_ms(60);

        // Scan addresses 0..32 for a responding PHY (Nexys A7 LAN8720A is typically addr 0 or 1).
        self.phy_addr = None;
        self.phy_id = (0, 0);
        let deadline = get_time_ms().saturating_add(300);
        loop {
            for addr in 0u8..32 {
                if let Some(id1) = self.mdio_read(addr, MII_PHYSID1) {
                    if id1 != 0 && id1 != 0xffff {
                        let id2 = self.mdio_read(addr, MII_PHYSID2).unwrap_or(0);
                        self.phy_addr = Some(addr);
                        self.phy_id = (id1, id2);
                        // Ensure auto-negotiation is enabled (BMCR bit 12) and restart once.
                        if let Some(bmcr) = self.mdio_read(addr, MII_BMCR) {
                            let target = (bmcr & !(1 << 11) & !(1 << 14)) | (1 << 12) | (1 << 9);
                            let _ = self.mdio_write(addr, MII_BMCR, target);
                        }
                        return;
                    }
                }
            }
            if get_time_ms() >= deadline {
                return;
            }
            Self::spin_delay_ms(10);
        }
    }

    fn read_link_info(&self) -> (bool, u16, bool) {
        let Some(addr) = self.phy_addr else {
            return (false, 0, false);
        };
        // IEEE 802.3 BMSR bit 2 (link status) is latch-low; read twice for live state.
        let _ = self.mdio_read(addr, MII_BMSR);
        let Some(bmsr) = self.mdio_read(addr, MII_BMSR) else {
            return (false, 0, false);
        };
        let link_up = (bmsr & (1 << 2)) != 0;
        if !link_up {
            return (false, 0, false);
        }
        // LAN8720A PHY Special Control/Status Register (reg 31) bits [4:2].
        if self.phy_id.0 == 0x0007 {
            if let Some(pscsr) = self.mdio_read(addr, LAN8720_PSCSR) {
                if (pscsr & (1 << 12)) != 0 {
                    return match (pscsr >> 2) & 0x7 {
                        0b001 => (true, 10, false),
                        0b101 => (true, 10, true),
                        0b010 => (true, 100, false),
                        0b110 => (true, 100, true),
                        _ => (true, 100, true),
                    };
                }
            }
        }
        (true, 100, true)
    }

    fn refill_rx_ring(&mut self) {
        loop {
            let rx_next = (self.rx_inp + 1) & self.ring_mask;
            if rx_next == self.rx_out {
                break;
            }
            let pa = self.rx_slots[self.rx_inp].pa;
            let size_hi = if self.dma_addr_bits > 32 {
                ((pa >> 32) as u32) << 16
            } else {
                0
            };
            self.reg_write(Self::rx_desc_offset(self.rx_inp, reg::DESC_ADDR), pa as u32);
            fence(Ordering::SeqCst);
            self.reg_write(
                Self::rx_desc_offset(self.rx_inp, reg::DESC_SIZE),
                (RX_BUF_CAP as u32) | size_hi,
            );
            fence(Ordering::SeqCst);
            self.reg_write(reg::RX_INP, rx_next as u32);
            self.rx_inp = rx_next;
        }
    }

    fn quiesce_and_sync_rings(&mut self) {
        self.reg_write(reg::INT_ENABLE, 0);
        self.reg_write(reg::NIC_CONTROL, 0);
        let deadline = get_time_ms().saturating_add(100);
        while (self.reg_read(reg::NIC_STATUS) & (NIC_STATUS_RX_BUSY | NIC_STATUS_TX_BUSY)) != 0 {
            if get_time_ms() >= deadline {
                break;
            }
            spin_loop();
        }
        // Clear pending RX/TX interrupt bits (writing 0 clears bits 16 and 17 in `ethernet.v`).
        self.reg_write(reg::INT_STATUS, 0);
        let rx_hw_out = (self.reg_read(reg::RX_OUT) as usize) & self.ring_mask;
        let tx_hw_out = (self.reg_read(reg::TX_OUT) as usize) & self.ring_mask;
        self.rx_inp = rx_hw_out;
        self.rx_out = rx_hw_out;
        self.tx_inp = tx_hw_out;
        self.tx_out = tx_hw_out;
        self.reg_write(reg::RX_INP, self.rx_inp as u32);
        self.reg_write(reg::RX_OUT, self.rx_out as u32);
        self.reg_write(reg::TX_INP, self.tx_inp as u32);
        self.reg_write(reg::TX_OUT, self.tx_out as u32);
    }

    /// Probe, reset PHY, allocate DMA rings, and enable RX/TX engines.
    pub fn probe_and_init(base: usize, mac: [u8; 6]) -> Result<Self, &'static str> {
        // Read hardware capability register (`ethernet.v:292-297`).
        let cap = unsafe { read_volatile((base + reg::CAPABILITY) as *const u32) };
        let dma_bits_raw = (cap >> 10) & 0x3f;
        let dma_addr_bits = if dma_bits_raw >= 24 { dma_bits_raw } else { 32 };
        let ptr_bits = ((cap >> 4) & 0x0f).clamp(1, 6);
        let ring_size = (1usize << ptr_bits).min(MAX_RING_SIZE);
        let has_mdio = (cap & (1 << 8)) != 0;

        let mut pages = Vec::new();
        let rx_slots = Self::alloc_slots(&mut pages, ring_size, dma_addr_bits)?;
        let tx_slots = Self::alloc_slots(&mut pages, ring_size, dma_addr_bits)?;

        let mut dev = Self {
            base,
            mac,
            ring_size,
            ring_mask: ring_size - 1,
            dma_addr_bits,
            has_mdio,
            phy_addr: None,
            phy_id: (0, 0),
            rx_inp: 0,
            rx_out: 0,
            tx_inp: 0,
            tx_out: 0,
            pages,
            rx_slots,
            tx_slots,
            rx_packets: 0,
            rx_bytes: 0,
            rx_errors: 0,
            tx_packets: 0,
            tx_bytes: 0,
            tx_drops: 0,
        };

        dev.quiesce_and_sync_rings();
        dev.reset_and_probe_phy();
        dev.refill_rx_ring();
        // Polling mode: keep hardware IRQ line masked, enable RX & TX DMA, keep PHY out of reset.
        dev.reg_write(reg::INT_ENABLE, 0);
        dev.reg_write(reg::NIC_CONTROL, NIC_CONTROL_EN_RX | NIC_CONTROL_EN_TX);
        fence(Ordering::SeqCst);

        let (link_up, speed_mbps, full_duplex) = dev.read_link_info();
        info!(
            "[axi-eth] init base={:#x} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ring={} dma={}b mdio={} phy={:?} id={:#06x}:{:#06x} link={} {}M {}",
            dev.base,
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
            dev.ring_size,
            dev.dma_addr_bits,
            dev.has_mdio,
            dev.phy_addr,
            dev.phy_id.0,
            dev.phy_id.1,
            if link_up { "UP" } else { "DOWN" },
            speed_mbps,
            if full_duplex { "FD" } else { "HD" },
        );

        Ok(dev)
    }

    /// Re-run PHY reset/probe and restart RX/TX DMA rings cleanly.
    pub fn reset_link(&mut self) {
        self.quiesce_and_sync_rings();
        self.reset_and_probe_phy();
        self.refill_rx_ring();
        self.reg_write(reg::INT_ENABLE, 0);
        self.reg_write(reg::NIC_CONTROL, NIC_CONTROL_EN_RX | NIC_CONTROL_EN_TX);
        fence(Ordering::SeqCst);
    }

    /// Return station MAC address.
    #[inline]
    pub fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    /// Reclaim completed TX slots so ring capacity stays accurate.
    fn reclaim_tx(&mut self) {
        let hw_tx_out = (self.reg_read(reg::TX_OUT) as usize) & self.ring_mask;
        self.tx_out = hw_tx_out;
    }

    /// Pop one valid received Ethernet frame into `out`, returning its length.
    ///
    /// Drops malformed/error frames automatically, replenishes RX descriptors,
    /// clears sticky status flags, and reclaims completed TX slots.
    pub fn pop_rx(&mut self, out: &mut [u8; RX_BUF_CAP]) -> Option<usize> {
        loop {
            let hw_rx_out = (self.reg_read(reg::RX_OUT) as usize) & self.ring_mask;
            if self.rx_out == hw_rx_out {
                self.reg_write(reg::INT_STATUS, 0);
                self.reclaim_tx();
                return None;
            }
            fence(Ordering::SeqCst);
            let idx = self.rx_out;
            let status = self.reg_read(Self::rx_desc_offset(idx, reg::DESC_STATUS));
            let done = (self.reg_read(Self::rx_desc_offset(idx, reg::DESC_DONE)) & 0x3fff) as usize;
            let valid = (status & (PKT_STATUS_BAD_FRAME | PKT_STATUS_BUS_ERROR)) == 0
                && done >= 14
                && done <= RX_BUF_CAP;
            if valid {
                let src = self.slot_slice(&self.rx_slots[idx], done);
                out[..done].copy_from_slice(src);
                self.rx_packets += 1;
                self.rx_bytes += done as u64;
                self.rx_out = (idx + 1) & self.ring_mask;
                self.refill_rx_ring();
                self.reg_write(reg::INT_STATUS, 0);
                self.reclaim_tx();
                return Some(done);
            }
            self.rx_errors += 1;
            self.rx_out = (idx + 1) & self.ring_mask;
            self.refill_rx_ring();
        }
    }

    /// Submit one raw Ethernet II frame (without FCS) to the TX DMA ring.
    pub fn send_frame(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.is_empty() || frame.len() > MAX_FRAME_LEN {
            self.tx_drops += 1;
            return Err("frame length out of range");
        }
        let wire_len = frame.len().max(MIN_FRAME_LEN);
        let tx_next = (self.tx_inp + 1) & self.ring_mask;
        self.reclaim_tx();
        if tx_next == self.tx_out {
            let deadline = get_time_ms().saturating_add(50);
            while tx_next == self.tx_out {
                self.reclaim_tx();
                if get_time_ms() >= deadline {
                    self.tx_drops += 1;
                    return Err("TX ring full timeout");
                }
                spin_loop();
            }
        }
        let idx = self.tx_inp;
        let page_idx = self.tx_slots[idx].page_idx;
        let page_off = self.tx_slots[idx].page_off;
        let pa = self.tx_slots[idx].pa;
        let dst = self.slot_slice_mut(page_idx, page_off, wire_len);
        dst[..frame.len()].copy_from_slice(frame);
        if wire_len > frame.len() {
            dst[frame.len()..wire_len].fill(0);
        }
        fence(Ordering::SeqCst);
        let size_hi = if self.dma_addr_bits > 32 {
            ((pa >> 32) as u32) << 16
        } else {
            0
        };
        self.reg_write(Self::tx_desc_offset(idx, reg::DESC_ADDR), pa as u32);
        fence(Ordering::SeqCst);
        self.reg_write(
            Self::tx_desc_offset(idx, reg::DESC_SIZE),
            (wire_len as u32) | size_hi,
        );
        fence(Ordering::SeqCst);
        self.reg_write(reg::TX_INP, tx_next as u32);
        self.tx_inp = tx_next;
        self.tx_packets += 1;
        self.tx_bytes += wire_len as u64;
        Ok(())
    }

    /// Return link state and hardware counters.
    pub fn status(&self) -> EthStatus {
        let (link_up, speed_mbps, full_duplex) = self.read_link_info();
        EthStatus {
            base: self.base,
            mac: self.mac,
            ring_size: self.ring_size,
            dma_addr_bits: self.dma_addr_bits,
            phy_addr: self.phy_addr,
            phy_id: self.phy_id,
            link_up,
            speed_mbps,
            full_duplex,
            nic_status: self.reg_read(reg::NIC_STATUS),
            rx_packets: self.rx_packets,
            rx_bytes: self.rx_bytes,
            rx_errors: self.rx_errors,
            tx_packets: self.tx_packets,
            tx_bytes: self.tx_bytes,
            tx_drops: self.tx_drops,
        }
    }
}

/// Optional shared driver handle wrapped in a `spin::Mutex`.
pub type SharedAxiEth = Mutex<AxiEth>;
