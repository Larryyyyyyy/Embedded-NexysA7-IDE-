//! Implementation of [`Processor`] and per-hart bootstrap processors.
//!
//! Here, the continuous operation of user apps in CPU is maintained,
//! the current running state of CPU is recorded,
//! and the replacement and transfer of control flow of different applications are executed.

use super::__switch;
use super::{fetch_task, TaskStatus};
use super::{ProcessControlBlock, TaskContext, TaskControlBlock};
use crate::cpu::current_hart_id;
use crate::cpu::HART_CAPACITY;
use crate::sync::UPSafeCell;
use crate::trap::TrapContext;
#[cfg(target_arch = "riscv64")]
use crate::mm::kernel_token;
#[cfg(target_arch = "loongarch64")]
use crate::mm::PhysAddr;
use alloc::{sync::Arc, vec::Vec};
use lazy_static::*;

/// Processor management structure.
pub struct Processor {
    current: Option<Arc<TaskControlBlock>>,
    pending_release: Option<Arc<TaskControlBlock>>,

    /// The basic control flow of each core, helping to select and switch process.
    idle_task_cx: TaskContext,
}

impl Processor {
    /// Create an empty per-hart processor record.
    pub fn new() -> Self {
        Self {
            current: None,
            pending_release: None,
            idle_task_cx: TaskContext::zero_init(),
        }
    }

    /// Get mutable reference to `idle_task_cx`.
    fn get_idle_task_cx_ptr(&mut self) -> *mut TaskContext {
        &mut self.idle_task_cx as *mut _
    }

    /// Get current task in moving semanteme.
    pub fn take_current(&mut self) -> Option<Arc<TaskControlBlock>> {
        self.current.take()
    }

    /// Get current task in cloning semanteme.
    pub fn current(&self) -> Option<Arc<TaskControlBlock>> {
        self.current.as_ref().map(Arc::clone)
    }

    pub fn set_pending_release(&mut self, task: Arc<TaskControlBlock>) {
        self.pending_release = Some(task);
    }

    pub fn take_pending_release(&mut self) -> Option<Arc<TaskControlBlock>> {
        self.pending_release.take()
    }
}

lazy_static! {
    static ref PROCESSORS: Vec<UPSafeCell<Processor>> = {
        let mut processors = Vec::with_capacity(HART_CAPACITY);
        for _ in 0..HART_CAPACITY {
            processors.push(unsafe { UPSafeCell::new(Processor::new()) });
        }
        processors
    };
}

fn processor_cell(hart_id: usize) -> &'static UPSafeCell<Processor> {
    &PROCESSORS[hart_id]
}

fn current_processor_cell() -> &'static UPSafeCell<Processor> {
    processor_cell(current_hart_id())
}

/// Reset the early processor record for a hart.
pub fn init_processor_for_hart(hart_id: usize) {
    let mut processor = processor_cell(hart_id).exclusive_access();
    *processor = Processor::new();
}

#[cfg(target_arch = "riscv64")]
fn prepare_task_for_hart(task: &Arc<TaskControlBlock>, hart_id: usize) {
    let task_inner = task.inner_exclusive_access();
    let trap_cx = task_inner.get_trap_cx();
    trap_cx.kernel_hartid = hart_id;
    trap_cx.kernel_satp = kernel_token();
    trap_cx.kernel_sp = task.kstack.get_top();
}

#[cfg(target_arch = "loongarch64")]
fn prepare_task_for_hart(_task: &Arc<TaskControlBlock>, _hart_id: usize) {}

/// Per-cpu idle loop used by secondary harts before SMP scheduling is enabled.
pub fn cpu_idle_loop(hart_id: usize) {
    crate::cpu::set_online(hart_id, true);
    loop {
        crate::cpu::set_idle(hart_id, true);
        #[cfg(target_arch = "riscv64")]
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
        #[cfg(target_arch = "loongarch64")]
        unsafe {
            core::arch::asm!("idle 0", options(nomem, nostack));
        }
    }
}

/// The main part of process execution and scheduling.
///
/// Every online RISC-V hart enters this scheduler loop.
pub fn run_tasks() {
    let hart_id = current_hart_id();
    crate::cpu::set_online(hart_id, true);
    loop {
        crate::cpu::set_idle(hart_id, true);
        release_pending_task(hart_id);
        let mut processor = current_processor_cell().exclusive_access();
        if let Some(task) = fetch_task() {
            crate::cpu::set_idle(hart_id, false);
            // log::info!("[sched] tid={} running", task.tid);
            prepare_task_for_hart(&task, hart_id);
            crate::timer::exit_idle();
            let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
            let mut task_inner = task.inner_exclusive_access();
            let next_task_cx_ptr = &task_inner.task_cx as *const TaskContext;
            task_inner.task_status = TaskStatus::Running;
            task_inner.running_on = Some(hart_id);
            task_inner.needs_enqueue = false;
            drop(task_inner);
            crate::cpu::set_active_token(hart_id, task.get_user_token());
            processor.current = Some(task);
            drop(processor);
            unsafe {
                __switch(idle_task_cx_ptr, next_task_cx_ptr);
            }
        } else {
            drop(processor);
            #[cfg(target_arch = "riscv64")]
            unsafe { core::arch::asm!("wfi", options(nomem, nostack)); }
        }
    }
}

/// Get current task through take, leaving a None in its place.
pub fn take_current_task() -> Option<Arc<TaskControlBlock>> {
    current_processor_cell().exclusive_access().take_current()
}

/// Restore the current task slot for the calling hart.
pub fn restore_current_task(task: Arc<TaskControlBlock>) {
    current_processor_cell().exclusive_access().current = Some(task);
}

/// Defer releasing a task's CPU ownership until the current hart has switched away from it.
pub fn defer_current_task_release(task: Arc<TaskControlBlock>) {
    current_processor_cell().exclusive_access().set_pending_release(task);
}

/// Get a copy of the current task.
pub fn current_task() -> Option<Arc<TaskControlBlock>> {
    current_processor_cell().exclusive_access().current()
}

/// Get current process.
pub fn current_process() -> Arc<ProcessControlBlock> {
    current_task().unwrap().process.upgrade().unwrap()
}

/// Get the current user token(addr of page table).
pub fn current_user_token() -> usize {
    let task = current_task().unwrap();
    task.get_user_token()
}

/// Get the mutable reference to trap context of current task.
pub fn current_trap_cx() -> &'static mut TrapContext {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .get_trap_cx()
}

/// Get the user virtual address of trap context.
#[cfg(target_arch = "riscv64")]
pub fn current_trap_cx_user_va() -> usize {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .res
        .as_ref()
        .unwrap()
        .trap_cx_user_va()
}

/// Kernel virtual address of the current task's trap context page (LoongArch DMW1).
#[cfg(target_arch = "loongarch64")]
pub fn current_trap_cx_pa() -> usize {
    let ppn = current_task().unwrap().inner_exclusive_access().trap_cx_ppn;
    crate::config::phys_to_cached_va(PhysAddr::from(ppn).0)
}

/// Get the top addr of kernel stack.
pub fn current_kstack_top() -> usize {
    current_task().unwrap().kstack.get_top()
}

/// Return to idle control flow for new scheduling.
pub fn schedule(switched_task_cx_ptr: *mut TaskContext) {
    let mut processor = current_processor_cell().exclusive_access();
    let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
    drop(processor);
    crate::timer::enter_idle();
    unsafe {
        __switch(switched_task_cx_ptr, idle_task_cx_ptr);
    }
}

fn release_pending_task(hart_id: usize) {
    crate::cpu::set_active_token(hart_id, 0);
    let task = {
        let mut processor = current_processor_cell().exclusive_access();
        processor.take_pending_release()
    };
    let Some(task) = task else {
        return;
    };
    let should_requeue = {
        let mut task_inner = task.inner_exclusive_access();
        if task_inner.running_on == Some(hart_id) {
            task_inner.running_on = None;
        }
        task_inner.task_status == TaskStatus::Ready && task_inner.needs_enqueue && !task_inner.in_ready_queue
    };
    if should_requeue {
        super::add_task(task);
    }
}
