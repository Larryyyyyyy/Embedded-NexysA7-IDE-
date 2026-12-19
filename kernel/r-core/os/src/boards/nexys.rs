//! Digilent Nexys A7-100T (`vivado-risc-v` Rocket Chip SoC) board support.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use fdt::Fdt;

/// Default CLINT/aclint-mtimer timebase frequency (`1 MHz` in `vivado-risc-v` `bootrom.dts`).
pub const DEFAULT_CLOCK_FREQ: usize = 1_000_000;
/// Default `mmc0@60000000` AXI-SD base physical address in `vivado-risc-v`.
pub const DEFAULT_AXI_SD_BASE: usize = 0x6000_0000;
/// Default AXI-SD controller input clock in Hz (`100 MHz` in `bootrom.dts`).
pub const DEFAULT_AXI_SD_CLOCK_HZ: usize = 100_000_000;
/// Default SD bus clock cap in Hz (`12.5 MHz` in `bootrom.dts`).
pub const DEFAULT_AXI_SD_MAX_FREQ_HZ: usize = 12_500_000;
/// Default SD bus width (`4`-bit in `bootrom.dts`).
pub const DEFAULT_AXI_SD_BUS_WIDTH: usize = 4;
/// Default `eth0@60020000` AXI Ethernet base physical address in `vivado-risc-v`.
pub const DEFAULT_AXI_ETH_BASE: usize = 0x6002_0000;
/// Default `eth0` MAC address (`[00 0a 35 00 00 04]` in `bootrom.dts`).
pub const DEFAULT_AXI_ETH_MAC: [u8; 6] = [0x00, 0x0a, 0x35, 0x00, 0x00, 0x04];

static RUNTIME_CLOCK_FREQ: AtomicUsize = AtomicUsize::new(DEFAULT_CLOCK_FREQ);
static HAS_VIRTIO_MMIO: AtomicBool = AtomicBool::new(false);
static HAS_AXI_SD: AtomicBool = AtomicBool::new(false);
static AXI_SD_BASE: AtomicUsize = AtomicUsize::new(DEFAULT_AXI_SD_BASE);
static AXI_SD_CLOCK_HZ: AtomicUsize = AtomicUsize::new(DEFAULT_AXI_SD_CLOCK_HZ);
static AXI_SD_MAX_FREQ_HZ: AtomicUsize = AtomicUsize::new(DEFAULT_AXI_SD_MAX_FREQ_HZ);
static AXI_SD_BUS_WIDTH: AtomicUsize = AtomicUsize::new(DEFAULT_AXI_SD_BUS_WIDTH);
static HAS_AXI_ETH: AtomicBool = AtomicBool::new(false);
static AXI_ETH_BASE: AtomicUsize = AtomicUsize::new(DEFAULT_AXI_ETH_BASE);
static AXI_ETH_MAC_PACKED: AtomicU64 = AtomicU64::new(0x000a_3500_0004);

/// Return the active timer timebase frequency in Hz (from FDT, or Nexys default `1 MHz`).
#[inline]
pub fn clock_freq() -> usize {
    RUNTIME_CLOCK_FREQ.load(Ordering::Relaxed)
}

/// Return whether the booted FDT exposes a QEMU `virtio,mmio` block bus.
#[inline]
pub fn has_virtio_mmio() -> bool {
    HAS_VIRTIO_MMIO.load(Ordering::Acquire)
}

/// Return whether the booted FDT exposes a `vivado-risc-v` AXI SD controller (`riscv,axi-sd-card-1.0`).
#[inline]
pub fn has_axi_sd() -> bool {
    HAS_AXI_SD.load(Ordering::Acquire)
}

/// Return `(base_pa, input_clock_hz, max_freq_hz, bus_width)` for `mmc0` if present in FDT.
pub fn axi_sd_config() -> Option<(usize, usize, usize, usize)> {
    if !has_axi_sd() {
        return None;
    }
    Some((
        AXI_SD_BASE.load(Ordering::Acquire),
        AXI_SD_CLOCK_HZ.load(Ordering::Acquire),
        AXI_SD_MAX_FREQ_HZ.load(Ordering::Acquire),
        AXI_SD_BUS_WIDTH.load(Ordering::Acquire),
    ))
}

/// Return whether the booted FDT exposes a `vivado-risc-v` AXI Ethernet MAC (`riscv,axi-ethernet-1.0`).
#[inline]
pub fn has_axi_eth() -> bool {
    HAS_AXI_ETH.load(Ordering::Acquire)
}

/// Return `(base_pa, mac_addr)` for `eth0` if present in FDT.
pub fn axi_eth_config() -> Option<(usize, [u8; 6])> {
    if !has_axi_eth() {
        return None;
    }
    let packed = AXI_ETH_MAC_PACKED.load(Ordering::Acquire);
    let mac = [
        ((packed >> 40) & 0xff) as u8,
        ((packed >> 32) & 0xff) as u8,
        ((packed >> 24) & 0xff) as u8,
        ((packed >> 16) & 0xff) as u8,
        ((packed >> 8) & 0xff) as u8,
        (packed & 0xff) as u8,
    ];
    Some((AXI_ETH_BASE.load(Ordering::Acquire), mac))
}

fn pack_mac(mac: [u8; 6]) -> u64 {
    ((mac[0] as u64) << 40)
        | ((mac[1] as u64) << 32)
        | ((mac[2] as u64) << 24)
        | ((mac[3] as u64) << 16)
        | ((mac[4] as u64) << 8)
        | (mac[5] as u64)
}

/// Populate `clock_freq()`, `mmc0` AXI-SD config, and QEMU VirtIO availability from the FDT passed in `a1`.
pub fn init_from_fdt(dtb_pa: usize) {
    if dtb_pa == 0 {
        return;
    }
    if let Ok(fdt) = unsafe { Fdt::from_ptr(dtb_pa as *const u8) } {
        if let Some(freq) = parse_timebase_frequency(&fdt).filter(|&freq| freq > 0) {
            RUNTIME_CLOCK_FREQ.store(freq, Ordering::Relaxed);
        }
        let has_virtio = fdt.all_nodes().any(|node| {
            node.compatible()
                .map_or(false, |compat| compat.all().any(|c| c == "virtio,mmio"))
        });
        HAS_VIRTIO_MMIO.store(has_virtio, Ordering::Release);

        if let Some(mmc) = fdt.all_nodes().find(|node| {
            node.compatible().map_or(false, |compat| {
                compat.all().any(|c| c == "riscv,axi-sd-card-1.0")
            })
        }) {
            let parse_prop = |name| mmc.property(name).and_then(|prop| parse_be_usize(prop.value));
            let base = mmc
                .reg()
                .and_then(|mut regs| regs.next())
                .map(|region| region.starting_address as usize)
                .filter(|&addr| addr != 0)
                .unwrap_or(DEFAULT_AXI_SD_BASE);
            let clk = parse_prop("clock")
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_AXI_SD_CLOCK_HZ);
            let max_freq = parse_prop("max-frequency")
                .filter(|&v| v > 0)
                .unwrap_or(DEFAULT_AXI_SD_MAX_FREQ_HZ);
            let bus_width = parse_prop("bus-width")
                .filter(|&v| v == 1 || v == 4)
                .unwrap_or(DEFAULT_AXI_SD_BUS_WIDTH);

            AXI_SD_BASE.store(base, Ordering::Relaxed);
            AXI_SD_CLOCK_HZ.store(clk, Ordering::Relaxed);
            AXI_SD_MAX_FREQ_HZ.store(max_freq, Ordering::Relaxed);
            AXI_SD_BUS_WIDTH.store(bus_width, Ordering::Relaxed);
            HAS_AXI_SD.store(true, Ordering::Release);
        }

        if let Some(eth) = fdt.all_nodes().find(|node| {
            node.compatible().map_or(false, |compat| {
                compat.all().any(|c| c == "riscv,axi-ethernet-1.0")
            })
        }) {
            let base = eth
                .reg()
                .and_then(|mut regs| regs.next())
                .map(|region| region.starting_address as usize)
                .filter(|&addr| addr != 0)
                .unwrap_or(DEFAULT_AXI_ETH_BASE);
            let mac = eth
                .property("local-mac-address")
                .and_then(|prop| {
                    if prop.value.len() == 6 {
                        Some([
                            prop.value[0],
                            prop.value[1],
                            prop.value[2],
                            prop.value[3],
                            prop.value[4],
                            prop.value[5],
                        ])
                    } else {
                        None
                    }
                })
                .unwrap_or(DEFAULT_AXI_ETH_MAC);
            AXI_ETH_BASE.store(base, Ordering::Relaxed);
            AXI_ETH_MAC_PACKED.store(pack_mac(mac), Ordering::Relaxed);
            HAS_AXI_ETH.store(true, Ordering::Release);
        }
    }
}

fn parse_be_usize(bytes: &[u8]) -> Option<usize> {
    match bytes.len() {
        4 => Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize),
        8 => Some(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]) as usize),
        _ => None,
    }
}

fn parse_timebase_frequency(fdt: &Fdt<'_>) -> Option<usize> {
    let prop = fdt
        .find_node("/cpus")
        .and_then(|cpus| cpus.property("timebase-frequency"))
        .or_else(|| {
            fdt.find_node("/cpus/cpu@0")
                .and_then(|cpu| cpu.property("timebase-frequency"))
        })?;
    parse_be_usize(prop.value)
}

/// MMIO regions mapped into the kernel address space (`vivado-risc-v` AXI SD/UART/ETH + QEMU VirtIO).
pub const MMIO: &[(usize, usize)] = &[
    (0x1000_1000, 0x00_1000), // QEMU virtio-mmio (pre-SD QEMU verification only)
    (0x6000_0000, 0x01_0000), // vivado-risc-v mmc0 (AXI SD card controller)
    (0x6001_0000, 0x01_0000), // vivado-risc-v uart0 (AXI UART controller)
    (0x6002_0000, 0x01_0000), // vivado-risc-v eth0 (AXI Ethernet controller)
];

/// Exit interface shared with the QEMU board implementation.
pub trait QEMUExit {
    /// Stop execution with the supplied status code.
    fn exit(&self, code: u32) -> !;
    /// Stop execution after successful completion.
    fn exit_success(&self) -> !;
    /// Stop execution after failed completion.
    fn exit_failure(&self) -> !;
}

/// Nexys A7 (`vivado-risc-v`) OpenSBI shutdown handle.
pub struct NexysA7;

impl QEMUExit for NexysA7 {
    fn exit(&self, _code: u32) -> ! {
        crate::sbi::shutdown()
    }

    fn exit_success(&self) -> ! {
        self.exit(0)
    }

    fn exit_failure(&self) -> ! {
        self.exit(1)
    }
}

/// Global board exit handle used when initproc terminates.
pub const QEMU_EXIT_HANDLE: NexysA7 = NexysA7;
