//! Implementation of [`TaskManager`]
//!
//! It is only used to manage processes and schedule process based on ready queue.
//! Other CPU process monitoring functions are in Processor.

use super::{ProcessControlBlock, TaskControlBlock, TaskStatus};
use crate::sync::SpinLock;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicUsize, Ordering};
use lazy_static::*;
use crate::cpu::{current_hart_id, is_online, HART_CAPACITY};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SchedKey {
    RealTime(Reverse<isize>),
    Normal(Reverse<isize>),
}

///A array of `TaskControlBlock` that is thread-safe
pub struct TaskManager {
    ready_queue: BTreeMap<SchedKey, VecDeque<Arc<TaskControlBlock>>>,
    runnable_count: usize,
    
    /// The stopping task, leave a reference so that the kernel stack will not be recycled when switching tasks
    stop_task: Option<Arc<TaskControlBlock>>,
}

/// A simple FIFO scheduler.
impl TaskManager {
    ///Creat an empty TaskManager
    pub fn new() -> Self {
        Self {
            ready_queue: BTreeMap::new(),
            runnable_count: 0,
            stop_task: None,
        }
    }
    /// Add process back to ready queue
    pub fn add(&mut self, task: Arc<TaskControlBlock>, wakeup: bool) {
        const SCHED_FIFO: usize = 1;
        const SCHED_RR: usize = 2;
        let (policy, priority, _stride) = {
            let mut inner = task.inner_exclusive_access();
            if inner.in_ready_queue || inner.running_on.is_some() {
                return;
            }
            inner.in_ready_queue = true;
            inner.needs_enqueue = false;
            (inner.policy, inner.priority as isize, inner.stride)
        };
        let key = if policy == SCHED_FIFO || policy == SCHED_RR {
            SchedKey::RealTime(Reverse(priority))
        } else {
            SchedKey::Normal(Reverse(priority))
        };
        let queue = self.ready_queue.entry(key).or_insert_with(VecDeque::new);
        if wakeup {
            queue.push_front(task);
        } else {
            queue.push_back(task);
        }
        self.runnable_count += 1;
    }
    /// Take a process out of the ready queue
    pub fn fetch(&mut self) -> Option<Arc<TaskControlBlock>> {
        while let Some((&key, _)) = self.ready_queue.first_key_value() {
            if let Some(task) = self.try_fetch_from_queue(key, |_| true) {
                return Some(task);
            }
        }
        None
    }
    /// 从指定优先级的队列中取出满足条件的任务
    fn try_fetch_from_queue(
        &mut self,
        key: SchedKey,
        predicate: impl Fn(&Arc<TaskControlBlock>) -> bool,
    ) -> Option<Arc<TaskControlBlock>> {
        const SCHED_FIFO: usize = 1;
        const SCHED_RR: usize = 2;
        let hart_id = current_hart_id();
        let (selected, empty_after) = {
            let queue = self.ready_queue.get_mut(&key)?;
            let pos = queue.iter().position(|task| predicate(task))?;
            let task = queue.remove(pos)?;
            (task, queue.is_empty())
        };
        self.runnable_count = self.runnable_count.saturating_sub(1);
        if empty_after {
            self.ready_queue.remove(&key);
        }
        let mut inner = selected.inner_exclusive_access();
        if !inner.in_ready_queue || inner.running_on.is_some() || inner.task_status != TaskStatus::Ready {
            //log::info!("[sched] DROP tid={} in_ready={} running_on={:?} status={:?}", selected.tid, inner.in_ready_queue, inner.running_on, inner.task_status);
            return None;
        }
        inner.in_ready_queue = false;
        inner.running_on = Some(hart_id);
        inner.needs_enqueue = false;
        if inner.policy != SCHED_FIFO && inner.policy != SCHED_RR {
            inner.stride += inner.pass;
        }
        drop(inner);
        Some(selected)
    }
    pub fn remove(&mut self, task: Arc<TaskControlBlock>) {
        const SCHED_FIFO: usize = 1;
        const SCHED_RR: usize = 2;
        let key = {
            let inner = task.inner_exclusive_access();
            if inner.policy == SCHED_FIFO || inner.policy == SCHED_RR {
                SchedKey::RealTime(Reverse(inner.priority as isize))
            } else {
                SchedKey::Normal(Reverse(inner.priority as isize))
            }
        };
        if let Some(queue) = self.ready_queue.get_mut(&key) {
            if let Some(pos) = queue.iter().position(|t| Arc::ptr_eq(t, &task)) {
                queue.remove(pos);
                self.runnable_count = self.runnable_count.saturating_sub(1);
                let mut inner = task.inner_exclusive_access();
                inner.in_ready_queue = false;
                if queue.is_empty() {
                    self.ready_queue.remove(&key);
                }
            }
        }
    }
    /// Add a task to stopping task
    pub fn add_stop(&mut self, task: Arc<TaskControlBlock>) {
        // NOTE: as the last stopping task has completely stopped (not
        // using kernel stack any more, at least in the single-core
        // case) so that we can simply replace it;
        self.stop_task = Some(task);
    }
    /// Peek the highest priority of real-time tasks, return -1 if no real-time task is ready
    pub fn peek_highest_rt_priority(&self) -> i32 {
        match self.ready_queue.first_key_value() {
            Some((SchedKey::RealTime(Reverse(prio)), _)) => *prio as i32,
            _ => -1,
        }
    }
}

lazy_static! {
    /// Per-hart run queues. Cross-hart locking is only needed for work stealing.
    static ref TASK_MANAGERS: Vec<SpinLock<TaskManager>> = {
        let mut managers = Vec::with_capacity(HART_CAPACITY);
        for _ in 0..HART_CAPACITY {
            managers.push(SpinLock::new(TaskManager::new()));
        }
        managers
    };
    /// PID2PCB instance (map of pid to pcb)
    pub static ref PID2PCB: SpinLock<BTreeMap<usize, Arc<ProcessControlBlock>>> =
        SpinLock::new(BTreeMap::new());
    static ref RUNNABLE_COUNTS: Vec<AtomicUsize> = {
        let mut counts = Vec::with_capacity(HART_CAPACITY);
        for _ in 0..HART_CAPACITY {
            counts.push(AtomicUsize::new(0));
        }
        counts
    };
}

static READY_HARTS: AtomicUsize = AtomicUsize::new(0);

fn update_ready_bit(hart_id: usize, manager: &TaskManager) {
    RUNNABLE_COUNTS[hart_id].store(manager.runnable_count, Ordering::Release);
    let bit = 1usize << hart_id;
    if manager.ready_queue.is_empty() {
        READY_HARTS.fetch_and(!bit, Ordering::Release);
    } else {
        READY_HARTS.fetch_or(bit, Ordering::Release);
    }
}

#[allow(unused)]
fn least_loaded_hart(mask: usize, preferred: usize) -> usize {
    let mut selected = if preferred < HART_CAPACITY && mask & (1usize << preferred) != 0 {
        preferred
    } else {
        mask.trailing_zeros() as usize
    };
    let mut selected_load = RUNNABLE_COUNTS[selected].load(Ordering::Acquire);
    for hart_id in 0..HART_CAPACITY {
        if mask & (1usize << hart_id) == 0 {
            continue;
        }
        let load = RUNNABLE_COUNTS[hart_id].load(Ordering::Acquire);
        if load < selected_load {
            selected = hart_id;
            selected_load = load;
        }
    }
    selected
}

fn enqueue_task(task: Arc<TaskControlBlock>, wakeup: bool) {
    let home_hart = task.home_hart;
    // let online = online_hart_mask();
    let fallback = if home_hart < HART_CAPACITY && is_online(home_hart) {
        home_hart
    } else {
        error!("It should not happen in enqueue_task {}", home_hart);
        current_hart_id()
    };
    let target_hart = if wakeup {
        fallback
        // let idle = idle_hart_mask() & online;
        // if idle != 0 {
        //     least_loaded_hart(idle, fallback)
        // } else if online != 0 {
        //     least_loaded_hart(online, fallback)
        // } else {
        //    fallback
        // }
    } else {
        fallback
    };
    {
        let mut manager = TASK_MANAGERS[target_hart].lock();
        manager.add(task, wakeup);
        // update_ready_bit(target_hart, &manager);
    }
    #[cfg(target_arch = "riscv64")]
    if target_hart != current_hart_id() && crate::cpu::is_idle(target_hart) {
        let _ = crate::sbi::send_ipi(1usize << target_hart);
    }
}

/// Add a task to ready queue
pub fn add_task(task: Arc<TaskControlBlock>) {
    enqueue_task(task, false);
}

fn add_woken_task(task: Arc<TaskControlBlock>) {
    enqueue_task(task, true);
}

/// 子进程退出时唤醒父进程的主线程（SIGCHLD 通知）
pub fn wakeup_parent_main(process: &Arc<ProcessControlBlock>) {
    let task = process.inner_exclusive_access().get_task(0);
    if let Some(task) = task {
        // 复用 wakeup_task：正确处理 Blocked / Blocking / running_on 三种情况。
        // 自实现版本漏了 running_on 判断——父进程已 Blocked 但 running_on 未清时，
        // add_task 会因 running_on.is_some() 被拒（且 needs_enqueue 仍为 false），
        // 导致父进程永久丢唤醒。
        wakeup_task(task);
    }
}

/// Wake up a task
pub fn wakeup_task(task: Arc<TaskControlBlock>) {
    trace!("kernel: TaskManager::wakeup_task global tid = {}", task.tid);
    let mut task_inner = task.inner_exclusive_access();
    match task_inner.task_status {
        TaskStatus::Blocked => {
            task_inner.task_status = TaskStatus::Ready;
            if task_inner.running_on.is_some() {
                task_inner.needs_enqueue = true;
                drop(task_inner);
            } else {
                drop(task_inner);
                add_woken_task(task);
            }
        }
        TaskStatus::Blocking => {
            task_inner.task_status = TaskStatus::Ready;
            task_inner.needs_enqueue = true;
        }
        _ => {}
    }
}

/// Remove a task from the ready queue
pub fn remove_task(task: Arc<TaskControlBlock>) {
    for (hart_id, manager) in TASK_MANAGERS.iter().enumerate() {
        let mut manager = manager.lock();
        manager.remove(Arc::clone(&task));
        update_ready_bit(hart_id, &manager);
    }
}

/// Fetch a task out of the ready queue
pub fn fetch_task() -> Option<Arc<TaskControlBlock>> {
    let hart_id = current_hart_id();
    {
        let mut manager = TASK_MANAGERS[hart_id].lock();
        let task = manager.fetch();
        update_ready_bit(hart_id, &manager);
        if task.is_some() {
            return task;
        }
    }
    // 注释核抢断
    // let ready_harts = READY_HARTS.load(Ordering::Acquire);
    // for offset in 1..HART_CAPACITY {
    //     let victim = (hart_id + offset) % HART_CAPACITY;
    //     if ready_harts & (1usize << victim) == 0 {
    //         continue;
    //     }
    //     let mut manager = TASK_MANAGERS[victim].lock();
    //     let task = manager.fetch();
    //     update_ready_bit(victim, &manager);
    //     if task.is_some() {
    //         return task;
    //     }
    // }
    None
}

/// Set a task to stop-wait status, waiting for its kernel stack out of use.
pub fn add_stopping_task(task: Arc<TaskControlBlock>) {
    TASK_MANAGERS[current_hart_id()].lock().add_stop(task);
}

/// Return the highest real-time priority runnable on this hart.
pub fn highest_ready_rt_priority() -> i32 {
    TASK_MANAGERS[current_hart_id()]
        .lock()
        .peek_highest_rt_priority()
}

/// Get process by pid
pub fn pid2process(pid: usize) -> Option<Arc<ProcessControlBlock>> {
    let map = PID2PCB.lock();
    map.get(&pid).map(Arc::clone)
}

/// Get process by pgid
pub fn pgid2processes(pgid: usize) -> Option<Vec<Arc<ProcessControlBlock>>> {
    let map = PID2PCB.lock();
    let mut procs = Vec::new();
    for (_, process) in map.iter() {
        // 这好像挺危险的, 谨慎使用
        if process.inner_exclusive_access().pgid as usize == pgid {
            procs.push(process.clone());
        }
    }
    if procs.is_empty() {
        return None;
    }
    else {
        return Some(procs);
    }
}

/// Get process by uid
pub fn uid2processes(uid: usize) -> Option<Vec<Arc<ProcessControlBlock>>> {
    let map = PID2PCB.lock();
    let mut procs = Vec::new();
    for (_, process) in map.iter() {
        // 这好像挺危险的, 谨慎使用
        if process.inner_exclusive_access().cred.uid as usize == uid {
            procs.push(process.clone());
        }
    }
    if procs.is_empty() {
        return None;
    }
    else {
        return Some(procs);
    }
}

/// Get task by tid
/// 暂时这么实现, 这种效率确实很低
pub fn tid2task(tid: usize) -> Option<Arc<TaskControlBlock>> {
    let map = PID2PCB.lock();
    for (_pid, process) in map.iter() {
        for task in &process.inner_exclusive_access().tasks {
            if let Some(task) = task {
                if task.tid == tid {
                    return Some(task.clone());
                }
            }
        }
    }
    None
}

/// Insert item(pid, pcb) into PID2PCB map (called by do_fork AND ProcessControlBlock::new)
pub fn insert_into_pid2process(pid: usize, process: Arc<ProcessControlBlock>) {
    PID2PCB.lock().insert(pid, process);
}

/// Remove item(pid, _some_pcb) from PDI2PCB map (called by exit_current_and_run_next)
pub fn remove_from_pid2process(pid: usize) {
    let mut map = PID2PCB.lock();
    if map.remove(&pid).is_none() {
        panic!("cannot find pid {} in PID2PCB!", pid);
    }
}
