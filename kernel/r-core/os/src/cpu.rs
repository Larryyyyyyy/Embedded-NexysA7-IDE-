//! Per-CPU bootstrap state.

use crate::sync::UPSafeCell;
use alloc::vec::Vec;
#[cfg(target_arch = "riscv64")]
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};
use lazy_static::*;
#[cfg(target_arch = "loongarch64")]
use loongArch64::register::crmd;

/// Number of RISC-V hart slots the kernel must safely index under `-smp 8`.
#[cfg(target_arch = "riscv64")]
pub const HART_CAPACITY: usize = 1;
/// Number of RISC-V harts that actively participate in scheduling.
#[cfg(all(target_arch = "riscv64", feature = "board-vf2"))]
pub const MAX_CPUS: usize = 1;
///Number of RISC-V harts that actively participate in scheduling.
#[cfg(all(target_arch = "riscv64", not(feature = "board-vf2")))]
pub const MAX_CPUS: usize = 1;
/// Loongarch
#[cfg(target_arch = "loongarch64")]
pub const HART_CAPACITY: usize = 12;
/// Loongarch
#[cfg(target_arch = "loongarch64")]
pub const MAX_CPUS: usize = 1;

/// Per-hart 中断嵌套状态，不经过 UPSafeCell，天然支持重入（push_off 可嵌套）。
struct PerHartIrq {
    noff: usize,
    intena: bool,
}

const ZERO_IRQ: PerHartIrq = PerHartIrq { noff: 0, intena: false };
/// 每个 hart 的中断嵌套深度和原始使能状态。
/// 仅本 hart 访问自己的槽位，无竞争，unsafe 仅用于绕过 borrow checker。
static mut IRQ_STATE: [PerHartIrq; HART_CAPACITY] = [ZERO_IRQ; HART_CAPACITY];

/// Per-hart local state used during early SMP bring-up.
pub struct CpuLocal {
    /// Hardware hart id.
    pub hart_id: usize,
    /// Whether this hart has reached Rust local initialization.
    pub started: bool,
    /// Whether this hart is online and available to run kernel control flow.
    pub online: bool,
    /// Whether this hart is currently parked in the per-cpu idle loop.
    pub idle: bool,
    /// Whether local timer interrupts are enabled on this hart.
    pub timer_enabled: bool,
}

impl CpuLocal {
    fn new(hart_id: usize) -> Self {
        Self {
            hart_id,
            started: false,
            online: false,
            idle: false,
            timer_enabled: false,
        }
    }
}

lazy_static! {
    static ref CPU_LOCALS: Vec<UPSafeCell<CpuLocal>> = {
        let mut cpus = Vec::with_capacity(HART_CAPACITY);
        for hart_id in 0..HART_CAPACITY {
            cpus.push(unsafe { UPSafeCell::new(CpuLocal::new(hart_id)) });
        }
        cpus
    };
}

static ONLINE_MASK: AtomicUsize = AtomicUsize::new(0);
static IDLE_MASK: AtomicUsize = AtomicUsize::new(0);
const ZERO_ATOMIC: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_TOKENS: [AtomicUsize; HART_CAPACITY] = [ZERO_ATOMIC; HART_CAPACITY];

fn cpu_local(hart_id: usize) -> &'static UPSafeCell<CpuLocal> {
    &CPU_LOCALS[hart_id]
}

/// Mark a hart as having entered Rust local initialization.
pub fn mark_started(hart_id: usize) {
    let mut cpu = cpu_local(hart_id).exclusive_access();
    cpu.started = true;
}

/// Mark whether a hart is online.
pub fn set_online(hart_id: usize, online: bool) {
    let mut cpu = cpu_local(hart_id).exclusive_access();
    cpu.online = online;
    let bit = 1usize << hart_id;
    if online {
        ONLINE_MASK.fetch_or(bit, Ordering::Release);
    } else {
        error!("It should not happen in set_online");
        ONLINE_MASK.fetch_and(!bit, Ordering::Release);
    }
}

/// Mark whether a hart is currently idle.
pub fn set_idle(hart_id: usize, idle: bool) {
    let mut cpu = cpu_local(hart_id).exclusive_access();
    cpu.idle = idle;
    let bit = 1usize << hart_id;
    if idle {
        IDLE_MASK.fetch_or(bit, Ordering::Release);
    } else {
        IDLE_MASK.fetch_and(!bit, Ordering::Release);
    }
}

/// Record whether local timer interrupts are enabled on a hart.
pub fn set_timer_enabled(hart_id: usize, enabled: bool) {
    let mut cpu = cpu_local(hart_id).exclusive_access();
    cpu.timer_enabled = enabled;
}

/// Return whether a hart has reached Rust local initialization.
pub fn is_started(hart_id: usize) -> bool {
    cpu_local(hart_id).exclusive_access().started
}

/// Return whether a hart is online.
pub fn is_online(hart_id: usize) -> bool {
    online_hart_mask() & (1usize << hart_id) != 0
}

/// Return whether a hart is currently idle.
pub fn is_idle(hart_id: usize) -> bool {
    IDLE_MASK.load(Ordering::Acquire) & (1usize << hart_id) != 0
}

/// Return a bit mask containing every idle hart.
pub fn idle_hart_mask() -> usize {
    IDLE_MASK.load(Ordering::Acquire)
}

/// Return a bit mask containing every online hart.
pub fn online_hart_mask() -> usize {
    ONLINE_MASK.load(Ordering::Acquire)
}

/// Record the user page-table token currently active on a hart.
pub fn set_active_token(hart_id: usize, token: usize) {
    ACTIVE_TOKENS[hart_id].store(token, Ordering::Release);
}

/// Return the page-table token active on a hart.
pub fn active_token(hart_id: usize) -> usize {
    ACTIVE_TOKENS[hart_id].load(Ordering::Acquire)
}

/// Return harts currently executing the specified user address space.
pub fn harts_with_active_token(token: usize) -> usize {
    if token == 0 {
        return online_hart_mask();
    }
    let mut mask = 0usize;
    for hart_id in 0..HART_CAPACITY {
        if ACTIVE_TOKENS[hart_id].load(Ordering::Acquire) == token {
            mask |= 1usize << hart_id;
        }
    }
    mask
}

/// Return the current hart id from the kernel `tp` register.
pub fn current_hart_id() -> usize {
    #[cfg(target_arch = "riscv64")]
    {
        let hart_id: usize;
        unsafe {
            asm!("mv {}, tp", out(reg) hart_id, options(nomem, nostack, preserves_flags));
        }
        hart_id
    }
    #[cfg(target_arch = "loongarch64")]
    loongArch64::register::cpuid::read().core_id()
}

static STATE: AtomicUsize = AtomicUsize::new(0);
/// 选择新任务分配的目标核
///
/// Tasks are spread over the harts that have completed local initialization.
pub fn select_hart() -> usize {
    let online = online_hart_mask();
    if online == 0 {
        error!("It should not happen in select_hart()");
        return 0;
    }
    let state = STATE.fetch_add(1, Ordering::Relaxed);
    for i in 0..HART_CAPACITY {
        let hart_id = (state.wrapping_add(i)) % HART_CAPACITY;
        if online & (1usize << hart_id) != 0 {
            return hart_id;
        }
    }
    error!("It should not happen in select_hart() endly");
    0
}

fn intr_get() -> bool {
    #[cfg(target_arch = "riscv64")]
    {
        riscv::register::sstatus::read().sie()
    }
    #[cfg(target_arch = "loongarch64")]
    crmd::read().ie()
}

fn intr_off() {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        riscv::register::sstatus::clear_sie();
    }
    #[cfg(target_arch = "loongarch64")]
    crmd::set_ie(false);
}

fn intr_on() {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        riscv::register::sstatus::set_sie();
    }
    #[cfg(target_arch = "loongarch64")]
    crmd::set_ie(true);
}

/// Disable local supervisor interrupts with per-hart nesting.
/// 使用独立 IRQ_STATE 数组而非 CPU_LOCALS，天然支持嵌套 push_off。
pub fn push_off() {
    let old = intr_get();
    intr_off();
    let hart_id = current_hart_id();
    let irq = unsafe { &mut IRQ_STATE[hart_id] };
    if irq.noff == 0 {
        irq.intena = old;
    }
    irq.noff += 1;
}

/// Restore local supervisor interrupts when the outermost critical section exits.
pub fn pop_off() {
    let hart_id = current_hart_id();
    let irq = unsafe { &mut IRQ_STATE[hart_id] };
    assert!(irq.noff > 0);
    assert!(!intr_get());
    irq.noff -= 1;
    if irq.noff == 0 && irq.intena {
        intr_on();
    }
}
