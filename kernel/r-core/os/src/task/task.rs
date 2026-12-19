//! Types related to task management & Functions for completely changing TCB

use super::id::TaskUserRes;
use super::{alloc_global_tid, kstack_alloc, KernelStack, ProcessControlBlock, TaskContext};
use crate::task::SignalFlags;
use crate::trap::TrapContext;
use crate::mm::PhysPageNum;
use crate::sync::{SpinLock, SpinLockGuard};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use spin::Mutex;

/// Task control block structure
pub struct TaskControlBlock {
    /// immutable
    pub process: Weak<ProcessControlBlock>,
    /// Home hart inherited from the owning process.
    pub home_hart: usize,
    /// Kernel stack corresponding to PID
    pub kstack: KernelStack,
    /// Global thread id (for gettid)
    pub tid: usize,
    /// mutable
    inner: SpinLock<TaskControlBlockInner>,
}

impl TaskControlBlock {
    /// Get the mutable reference of the inner TCB
    pub fn inner_exclusive_access(&self) -> SpinLockGuard<'_, TaskControlBlockInner> {
        self.inner.lock()
    }
    /// Try to get the mutable reference of the inner TCB, return None if already borrowed
    pub fn try_inner_exclusive_access(&self) -> Option<SpinLockGuard<'_, TaskControlBlockInner>> {
        self.inner.try_lock()
    }
    /// Get the address of app's page table
    pub fn get_user_token(&self) -> usize {
        let process = self.process.upgrade().unwrap();
        let inner = process.inner_exclusive_access();
        inner.memory_set.token()
    }
    /// Whether a signal should interrupt a blocking syscall (consumes ignored ones)
    pub fn has_pending_signals(&self) -> bool {
        super::task_has_interrupting_signal(self)
    }
}

pub struct TaskControlBlockInner {
    pub res: Option<TaskUserRes>,
    /// The physical page number of the frame where the trap context is placed
    pub trap_cx_ppn: PhysPageNum,
    /// Save task context
    pub task_cx: TaskContext,

    /// Maintain the execution status of the current process
    pub task_status: TaskStatus,
    /// It is set when active exit or execution error occurs
    pub exit_code: Option<i32>,
    
    /// Length the task has been running, used for scheduling
    pub stride: usize,
    /// Stride value, used for scheduling
    pub pass: usize,
    /// Schedule policy
    pub policy: usize,
    /// Priority for real-time scheduling, higher value means higher priority
    pub priority: usize,
    /// RR schedule time slice
    pub time_slice: usize,

    /// See sys_set_tid_address
    pub tid_clear_address: Option<usize>,

    /// Robust list head pointer
    pub robust_list_head: usize,
    /// Robust list length
    pub robust_list_len: usize,

    /// Signals to be handled
    pub signals: SignalFlags,
    /// Signals mask
    pub signals_mask: SignalFlags,
    /// queued real-time signals (signum 32..=64)
    pub rt_pending: super::signal::RtPending,
    /// 是否处于系统调用中断的处理中
    pub in_syscall: bool,
    /// 信号递送时保存 trap context 的用户栈地址（用于 sigreturn 恢复，栈结构支持嵌套）
    pub saved_trap_cx_addrs: Vec<usize>,
    /// 用于备份系统调用入口时
    pub orig_a0: usize,

    /// Futex key for the task, used for futex operations
    pub futex_key: Mutex<Option<crate::timer::FutexKey>>,

    /// 正在被某个核占据
    pub running_on: Option<usize>,
    ///
    pub in_ready_queue: bool,
    ///
    pub needs_enqueue: bool,
}

impl TaskControlBlockInner {
    pub fn get_trap_cx(&self) -> &'static mut TrapContext {
        self.trap_cx_ppn.get_mut()
    }

    pub fn enqueue_signal(&mut self, flag: crate::task::SignalFlags) {
        super::signal::enqueue_signal(&mut self.signals, &mut self.rt_pending, flag);
    }

    #[allow(unused)]
    fn get_status(&self) -> TaskStatus {
        self.task_status
    }
}

impl TaskControlBlock {
    /// Create a new task
    pub fn new(
        process: Arc<ProcessControlBlock>,
        ustack_base: usize,
        alloc_user_stack: bool,
        alloc_trap_cx: bool,
    ) -> Self {
        let home_hart = process.home_hart();
        let res = TaskUserRes::new(Arc::clone(&process), ustack_base, alloc_user_stack, alloc_trap_cx);
        let trap_cx_ppn = res.trap_cx_ppn();
        let kstack = kstack_alloc();
        let kstack_top = {
            #[cfg(target_arch = "riscv64")]
            {
                kstack.get_top()
            }
            #[cfg(target_arch = "loongarch64")]
            {
                kstack.get_top() - 32
            }
        };
        Self {
            process: Arc::downgrade(&process),
            home_hart,
            kstack,
            tid: alloc_global_tid(),
            inner: SpinLock::new(TaskControlBlockInner {
                res: Some(res),
                trap_cx_ppn,
                task_cx: TaskContext::goto_trap_return(kstack_top),
                task_status: TaskStatus::Ready,
                exit_code: None,
                stride: 0,
                pass: 1,
                policy: 0,
                priority: 0,
                time_slice: 5,
                tid_clear_address: None,
                robust_list_head: 0,
                robust_list_len: 0,
                signals: SignalFlags::empty(),
                signals_mask: SignalFlags::empty(),
                rt_pending: [0; super::signal::RT_PENDING_SLOTS],
                in_syscall: false,
                saved_trap_cx_addrs: Vec::new(),
                orig_a0: 0,
                futex_key: Mutex::new(None),
                running_on: None,
                in_ready_queue: false,
                needs_enqueue: false,
            })
        }
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
/// The execution status of the current process
pub enum TaskStatus {
    /// ready to run
    Ready,
    /// preparing to block but not yet switched out
    Blocking,
    /// running
    Running,
    /// blocked
    Blocked,
}
