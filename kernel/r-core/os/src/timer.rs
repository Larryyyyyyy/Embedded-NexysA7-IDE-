//! Timer-related functionality

use crate::config::clock_freq;
#[cfg(target_arch = "riscv64")]
use crate::sbi::set_timer;
use crate::sync::SpinLock;
use crate::task::{current_task, wakeup_task, TaskControlBlock, SignalFlags};
use alloc::{collections::{btree_map::BTreeMap, btree_set::BTreeSet, BinaryHeap}, vec::Vec, sync::Arc};
use core::cmp::Ordering;
use core::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use lazy_static::*;
#[cfg(target_arch = "riscv64")]
use riscv::register::time;
#[cfg(target_arch = "loongarch64")]
use loongArch64::register::tcfg;

/// The number of ticks per second
const TICKS_PER_SEC: usize = 100;
/// The number of milliseconds per second
const MSEC_PER_SEC: usize = 1000;
/// The number of microseconds per second
#[allow(dead_code)]
const MICRO_PER_SEC: usize = 1_000_000;

/// TimeVal struct represents a time value with seconds and usec
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TimeVal {
    /// Seconds
    pub sec: usize,
    /// Useconds
    pub usec: usize,
}

/// TimeSpec struct represents a time specification with seconds and nanoseconds
#[repr(C)]
#[derive(Debug)]
pub struct TimeSpec {
    /// Seconds
    pub sec: usize,
    /// Nanoseconds
    pub nsec: usize,
}

/// 定时器类型
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum TimerKind {
    /// 普通睡眠
    Sleep,
    /// ITIMER_REAL，到期发送 SIGALRM
    ITimerReal,
    /// ITIMER_VIRTUAL，到期发送 SIGVTALRM
    ITimerVirtual,
    /// ITIMER_PROF，到期发送 SIGPROF
    ITimerProf,
    /// timerfd 定时器
    TimerFd,
}

/// condvar for timer
pub struct TimerCondVar {
    /// The time when the timer expires, in microseconds
    pub expire_us: usize,
    /// The task to be woken up when the timer expires
    pub task: Arc<TaskControlBlock>,
    /// 定时器类型
    pub kind: TimerKind,
}

impl PartialEq for TimerCondVar {
    fn eq(&self, other: &Self) -> bool {
        self.expire_us == other.expire_us
    }
}
impl Eq for TimerCondVar {}
impl PartialOrd for TimerCondVar {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        let a = -(self.expire_us as isize);
        let b = -(other.expire_us as isize);
        Some(a.cmp(&b))
    }
}

impl Ord for TimerCondVar {
    fn cmp(&self, other: &Self) -> Ordering {
        self.partial_cmp(other).unwrap()
    }
}

/// 定时器信息
pub struct TimerInfo {
    /// it_interval(16) + it_value(16)，未启动时全零
    pub itimerspec: [u8; 32],
}

/// Futex queue key: private=(true, token, va); shared=(false, 0, pa)
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct FutexKey {
    /// true = process-private futex
    pub private: bool,
    /// address-space token if private, else 0
    pub space: usize,
    /// virtual address if private, physical address if shared
    pub addr: usize,
}

/// One futex waiter entry (per-task bitset for WAIT_BITSET matching)
pub struct FutexWaiter {
    /// waiting task
    pub task: Arc<TaskControlBlock>,
    /// bitset for WAKE_BITSET matching (`!0` = match any)
    pub bitset: u32,
}

lazy_static! {
    /// TIMERS: global instance: set of timer condvars
    static ref TIMERS: SpinLock<BinaryHeap<TimerCondVar>> =
        SpinLock::new(BinaryHeap::<TimerCondVar>::new());
    /// TIMERFD_FDS: global instance: set of timerfd fds
    pub static ref TIMERFD_FDS: SpinLock<BTreeSet<usize>> =
        SpinLock::new(BTreeSet::new());
    /// NEXT_TIMER_ID: global instance: next timer id
    pub static ref NEXT_TIMER_ID: SpinLock<usize> = SpinLock::new(0);
    /// SYS_TIMERS: global instance: set of system timers
    pub static ref SYS_TIMERS: SpinLock<BTreeMap<usize, TimerInfo>> =
        SpinLock::new(BTreeMap::new());
    /// FUTEX_QUEUE: key -> waiters (each with own bitset)
    pub static ref FUTEX_QUEUE: SpinLock<BTreeMap<FutexKey, Vec<FutexWaiter>>> =
        SpinLock::new(BTreeMap::new());
    /// CLOCK_REALTIME 偏移量（tick 单位），clock_settime 设置，clock_gettime 读取, 单位s
    pub static ref REALTIME_OFFSET: SpinLock<i64> =
        SpinLock::new(1788181417);
}

/// 添加定时器（微秒精度）
pub fn add_timer(expire_us: usize, task: Arc<TaskControlBlock>) {
    add_timer_kind(expire_us, task, TimerKind::Sleep);
}

/// 添加指定类型的定时器（微秒精度）
pub fn add_timer_kind(expire_us: usize, task: Arc<TaskControlBlock>, kind: TimerKind) {
    let now = get_time_us();
    trace!(
        "kernel:pid[{}] add_timer kind={:?} expire_us={} now={} delay_us={}",
        current_task().unwrap().process.upgrade().unwrap().getpid(), kind, expire_us, now,
        if expire_us > now { expire_us - now } else { 0 }
    );
    let mut timers = TIMERS.lock();
    timers.push(TimerCondVar { expire_us, task, kind });
}

/// Remove a timer
pub fn remove_timer(task: Arc<TaskControlBlock>) {
    let mut timers = TIMERS.lock();
    let mut temp = BinaryHeap::<TimerCondVar>::new();
    for condvar in timers.drain() {
        if Arc::as_ptr(&task) != Arc::as_ptr(&condvar.task) {
            temp.push(condvar);
        }
    }
    timers.clear();
    timers.append(&mut temp);
}

/// Remove a timer
pub fn remove_timer_kind(task: Arc<TaskControlBlock>, kind: TimerKind) {
    let mut timers = TIMERS.lock();
    let mut temp = BinaryHeap::<TimerCondVar>::new();
    trace!("kernel:pid[{}] remove_timer kind={:?}",
    current_task().unwrap().process.upgrade().unwrap().getpid(), kind);
    for condvar in timers.drain() {
        if Arc::as_ptr(&task) == Arc::as_ptr(&condvar.task) && condvar.kind == kind {
            continue; 
        }
        temp.push(condvar);
    }
    timers.clear();
    timers.append(&mut temp);
}

/// 检查并处理到期的定时器
pub fn check_timer() {
    let current_us = get_time_us();
    let mut timers = TIMERS.lock();
    let mut expired = Vec::new();
    // 先收集所有到期定时器
    while let Some(timer) = timers.peek() {
        if timer.expire_us <= current_us {
            let t = timers.pop().unwrap();
            expired.push(t);
        } else {
            break;
        }
    }
    drop(timers);
    // 处理到期定时器
    let mut to_rearm = Vec::new();
    // trace!("[check_timer] processing {} expired timers", expired.len());
    for (_i, timer) in expired.iter().enumerate() {
        match timer.kind {
            // 🌟 核心修改点 2：统一处理三种区间计时器
            TimerKind::ITimerReal | TimerKind::ITimerVirtual | TimerKind::ITimerProf => {
                if let Some(proc) = timer.task.process.upgrade() {
                    let mut inner = proc.inner_exclusive_access();
                    let (idx, signal) = match timer.kind {
                        TimerKind::ITimerReal => (0, SignalFlags::SIGALRM),
                        TimerKind::ITimerVirtual => (1, SignalFlags::SIGVTALRM),
                        TimerKind::ITimerProf => (2, SignalFlags::SIGPROF),
                        _ => unreachable!(),
                    };
                    inner.enqueue_signal(signal);
                    let (ival_sec, ival_usec, _, _, _) = inner.itimers[idx];
                    if ival_sec > 0 || ival_usec > 0 {
                        let now_us = get_time_us() as u64;
                        let next_us = now_us + (ival_sec as u64) * 1_000_000 + (ival_usec as u64);
                        inner.itimers[idx] = (ival_sec, ival_usec, ival_sec, ival_usec, now_us);
                        to_rearm.push((next_us as usize, Arc::clone(&timer.task), timer.kind));
                    }
                    drop(inner);
                }
            }
            TimerKind::Sleep => {
                trace!("[check_timer] Sleep timer expired, waking task tid={}", timer.task.tid);
            }
            TimerKind::TimerFd => {
                // timerfd 定时器到期，唤醒任务即可
                // 实际的 count 累计由 TimerFd::read() 完成
                trace!("[check_timer] TimerFd expired, waking task tid={}", timer.task.tid);
            }
        }
        wakeup_task(Arc::clone(&timer.task));
    }
    // 重新注册周期性定时器
    if !to_rearm.is_empty() {
        let mut timers = TIMERS.lock();
        for (next_us, task, kind) in to_rearm {
            timers.push(TimerCondVar { expire_us: next_us, task, kind });
        }
    }
}

#[cfg(target_arch = "riscv64")]
/// Get the current time in ticks (RISC-V `time` CSR).
pub fn get_time() -> usize {
    time::read()
}

#[cfg(target_arch = "loongarch64")]
/// Get the current time in ticks (LoongArch `rdtime.d`).
pub fn get_time() -> usize {
    let mut time: usize;
    unsafe {
        core::arch::asm!("rdtime.d {}, $zero", out(reg) time, options(nomem, nostack));
    }
    time
}

/// Get the current time in milliseconds
pub fn get_time_ms() -> usize {
    get_time() * MSEC_PER_SEC / clock_freq()
}

/// get current time in microseconds
pub fn get_time_us() -> usize {
    get_time() * MICRO_PER_SEC / clock_freq()
}

/// get current time in seconds
pub fn get_time_s() -> usize {
    get_time() / clock_freq()
}

/// get current time in nanoseconds
pub fn get_time_ns() -> usize {
    let ticks = get_time();
    let freq = clock_freq();
    const NS_PER_SEC: usize = 1_000_000_000;
    if ticks <= usize::MAX / NS_PER_SEC {
        ticks * NS_PER_SEC / freq
    } else {
        (ticks / freq) * NS_PER_SEC
            + (ticks % freq) * NS_PER_SEC / freq
    }
}

/// get current real (Unix) time in seconds (uptime + REALTIME_OFFSET)
pub fn get_real_time_s() -> usize {
    (get_time() / clock_freq()) + (*REALTIME_OFFSET.lock() as usize)
}

/// get current real (Unix) time in microseconds
pub fn get_real_time_us() -> usize {
    get_time_us().saturating_add((*REALTIME_OFFSET.lock() as usize).saturating_mul(MICRO_PER_SEC))
}

#[cfg(target_arch = "riscv64")]
/// Set the next timer interrupt (SBI `set_timer`).
pub fn set_next_trigger() {
    let time = get_time();
    let next = time + clock_freq() / TICKS_PER_SEC;
    set_timer(next);
}

#[cfg(target_arch = "loongarch64")]
/// Set the next timer interrupt (LoongArch TCFG one-shot).
pub fn set_next_trigger() {
    let interval = (clock_freq() / TICKS_PER_SEC) as u32;
    tcfg::set_init_val(interval as usize);
    tcfg::set_periodic(false);
    tcfg::set_en(true);
}

const ZERO_ATOMIC: AtomicUsize = AtomicUsize::new(0);
static TOTAL_IDLE_US: [AtomicUsize; crate::cpu::HART_CAPACITY] = [ZERO_ATOMIC; crate::cpu::HART_CAPACITY];
static IDLE_ENTER_US: [AtomicUsize; crate::cpu::HART_CAPACITY] = [ZERO_ATOMIC; crate::cpu::HART_CAPACITY];

/// CPU 进入 idle 时调用
pub fn enter_idle() {
    let hart_id = crate::cpu::current_hart_id();
    let now = get_time_us();
    IDLE_ENTER_US[hart_id].store(now, AtomicOrdering::Release);
}

/// CPU 退出 idle 时调用（有任务可调度时）
pub fn exit_idle() {
    let hart_id = crate::cpu::current_hart_id();
    let now = get_time_us();
    let enter = IDLE_ENTER_US[hart_id].swap(0, AtomicOrdering::AcqRel);
    if enter > 0 {
        TOTAL_IDLE_US[hart_id].fetch_add(now.saturating_sub(enter), AtomicOrdering::Relaxed);
    }
}

/// 获取累计 CPU 空闲时间（微秒）
pub fn get_idle_us() -> usize {
    let now = get_time_us();
    let mut total = 0usize;
    for hart_id in 0..crate::cpu::HART_CAPACITY {
        total += TOTAL_IDLE_US[hart_id].load(AtomicOrdering::Relaxed);
        let enter = IDLE_ENTER_US[hart_id].load(AtomicOrdering::Acquire);
        if enter > 0 {
            total += now.saturating_sub(enter);
        }
    }
    total
}

