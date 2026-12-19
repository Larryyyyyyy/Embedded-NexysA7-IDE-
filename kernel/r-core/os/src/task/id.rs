//! Allocator for pid, task user resource, kernel stack using a simple recycle strategy.

use super::ProcessControlBlock;
use crate::config::{KERNEL_STACK_SIZE, PAGE_SIZE, TRAP_CONTEXT_BASE, USER_STACK_SIZE};
#[cfg(target_arch = "riscv64")]
use crate::config::TRAMPOLINE;
use crate::mm::{MapPermission, PhysPageNum, VirtAddr};
#[cfg(target_arch = "riscv64")]
use crate::mm::KERNEL_SPACE;
use crate::sync::SpinLock;
#[cfg(target_arch = "loongarch64")]
use alloc::vec;
use alloc::{
    collections::VecDeque,
    sync::{Arc, Weak},
    vec::Vec,
};
use lazy_static::*;

/// Allocator with a FIFO recycle strategy: recycled IDs below threshold stay pooled.
pub struct RecycleAllocator {
    current: usize,
    recycled: VecDeque<usize>,
    
 
}

/// Bits per word in the bitmap.


/// Don't reuse recycled IDs unless the pool has at least this many.
const RECYCLE_THRESHOLD: usize = 10;

impl RecycleAllocator {
    /// Create a new allocator
    pub fn new() -> Self {
        RecycleAllocator {
            current: 0,
            recycled: VecDeque::new(),
          
        }
    }
    /// allocate a new item
    pub fn alloc(&mut self) -> usize {
        if self.recycled.len() >= RECYCLE_THRESHOLD {
            self.recycled.pop_front().unwrap()
        } else {
            self.current += 1;
            self.current - 1
        }
    }
    /// deallocate an item
    pub fn dealloc(&mut self, id: usize) {
        assert!(id < self.current);
        assert!(
            !self.recycled.iter().any(|i| *i == id),
            "id {} has been deallocated!",
            id
        );
        self.recycled.push_back(id);
    }
}

lazy_static! {
    /// Glocal allocator for pid
    static ref PID_ALLOCATOR: SpinLock<RecycleAllocator> =
        SpinLock::new(RecycleAllocator::new());
    /// Global allocator for kernel stack
    static ref KSTACK_ALLOCATOR: SpinLock<RecycleAllocator> =
        SpinLock::new(RecycleAllocator::new());
    /// Global allocator for thread id (gettid)
    static ref TID_ALLOCATOR: SpinLock<RecycleAllocator> =
        SpinLock::new(RecycleAllocator::new());
    /// Global record of allocated pids
    pub static ref ALLOCATED_PIDS: SpinLock<Vec<bool>> =
        SpinLock::new(Vec::new());
}

/// The idle task's pid is 0
pub const IDLE_PID: usize = 0;

/// The init task's pid is 1
pub const INIT_PID: usize = 1;

/// A handle to a pid
pub struct PidHandle(pub usize);

/// Allocate a pid for a process
pub fn pid_alloc() -> PidHandle {
    let pid = PID_ALLOCATOR.lock().alloc();
    let mut allocated_pids = ALLOCATED_PIDS.lock();
    if pid >= allocated_pids.len() {
        allocated_pids.resize(pid + 1, false);
    }
    allocated_pids[pid] = true;
    PidHandle(pid)
}

/// Allocate a global thread id (for gettid)
pub fn alloc_global_tid() -> usize {
    TID_ALLOCATOR.lock().alloc()
}

/// Return pid list
pub fn get_pid_list() -> Vec<usize> {
    let allocated_pids = ALLOCATED_PIDS.lock();
    let mut pids = Vec::new();
    for (pid, used) in allocated_pids.iter().enumerate() {
        if *used == true {
            pids.push(pid);
        }
    }
    pids
}

impl Drop for PidHandle {
    fn drop(&mut self) {
        // trace!("drop pid {}", self.0);
        PID_ALLOCATOR.lock().dealloc(self.0);
        let mut allocated_pids = ALLOCATED_PIDS.lock();
        if self.0 < allocated_pids.len() {
            allocated_pids[self.0] = false;
        }
    }
}

/// Return (bottom, top) of a kernel stack in kernel space (RISC-V only, uses page table mapping under TRAMPOLINE).
#[cfg(target_arch = "riscv64")]
pub fn kernel_stack_position(kstack_id: usize) -> (usize, usize) {
    let top = TRAMPOLINE - kstack_id * (KERNEL_STACK_SIZE + PAGE_SIZE);
    let bottom = top - KERNEL_STACK_SIZE;
    (bottom, top)
}

/// Kernel stack for a task.
/// On RISC-V: holds only id, mapping managed by KERNEL_SPACE (framed area).
/// On LoongArch: stack memory is allocated from kernel heap (Arc<Vec<u128>>), virtual address is continuous.
pub struct KernelStack {
    id: usize,
    #[cfg(target_arch = "loongarch64")]
    inner: Arc<Vec<u128>>,
}

#[cfg(target_arch = "riscv64")]
impl KernelStack {
    /// Create a kernel stack handle; physical mapping is installed separately in `KERNEL_SPACE`.
    pub fn new(id: usize) -> Self {
        KernelStack { id }
    }
}

#[cfg(target_arch = "loongarch64")]
impl KernelStack {
    /// Create a kernel stack backed by heap-allocated storage.
    pub fn new(id: usize, inner: Arc<Vec<u128>>) -> Self {
        KernelStack { id, inner }
    }
}

/// Allocate a kernel stack for a task
pub fn kstack_alloc() -> KernelStack {
    let kstack_id = KSTACK_ALLOCATOR.lock().alloc();
    #[cfg(target_arch = "riscv64")]
    {
        let (kstack_bottom, kstack_top) = kernel_stack_position(kstack_id);
        KERNEL_SPACE.lock().insert_framed_area(
            kstack_bottom.into(),
            kstack_top.into(),
            MapPermission::R | MapPermission::W,
        );
        KernelStack::new(kstack_id)
    }
    #[cfg(target_arch = "loongarch64")]
    {
        // Allocate kernel stack from kernel heap (global allocator).
        // The Vec<u128> provides a continuous virtual address range for the stack.
        // Size is KERNEL_STACK_SIZE bytes, aligned to u128 for ABI compatibility.
        let len = KERNEL_STACK_SIZE / core::mem::size_of::<u128>();
        let vec: Vec<u128> = vec![0u128; len];
        let inner = Arc::new(vec);
        KernelStack::new(kstack_id, inner)
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        #[cfg(target_arch = "riscv64")]
        {
            let (kernel_stack_bottom, kernel_stack_top) = kernel_stack_position(self.id);
            let kernel_stack_bottom_va: VirtAddr = kernel_stack_bottom.into();
            let kernel_stack_top_va: VirtAddr = kernel_stack_top.into();
            KERNEL_SPACE
                .lock()
                .remove_framed_area(kernel_stack_bottom_va.into(), kernel_stack_top_va.into(), false);
        }
        // LoongArch: the Arc<Vec<u128>> field is dropped here automatically,
        // releasing the kernel stack heap memory. The stop_task mechanism ensures
        // this happens only after the context switch is complete.
        KSTACK_ALLOCATOR.lock().dealloc(self.id);
    }
}

impl KernelStack {
    /// Push a variable of type T into the top of the KernelStack and return its raw pointer
    #[allow(unused)]
    pub fn push_on_top<T>(&self, value: T) -> *mut T
    where
        T: Sized,
    {
        let kernel_stack_top = self.get_top();
        let ptr_mut = (kernel_stack_top - core::mem::size_of::<T>()) as *mut T;
        unsafe {
            *ptr_mut = value;
        }
        ptr_mut
    }
    /// return the top of the kernel stack
    pub fn get_top(&self) -> usize {
        #[cfg(target_arch = "riscv64")]
        {
            let (_, kernel_stack_top) = kernel_stack_position(self.id);
            kernel_stack_top
        }
        #[cfg(target_arch = "loongarch64")]
        {
            let bottom = self.inner.as_ptr() as usize;
            bottom + KERNEL_STACK_SIZE
        }
    }
}

/// User Resource for a task
pub struct TaskUserRes {
    /// task id
    pub tid: usize,
    /// user stack base
    pub ustack_base: usize,
    /// process belongs to
    pub process: Weak<ProcessControlBlock>,
    /// alloc_user_stack
    pub alloc_user_stack: bool,
    /// alloc_trap_cx
    pub alloc_trap_cx: bool,
}
/// Return the bottom addr (low addr) of the trap context for a task
fn trap_cx_bottom_from_tid(tid: usize) -> usize {
    TRAP_CONTEXT_BASE - tid * PAGE_SIZE
}
/// Return the bottom addr (high addr) of the user stack for a task
fn ustack_bottom_from_tid(ustack_base: usize, tid: usize) -> usize {
    ustack_base + tid * (PAGE_SIZE + USER_STACK_SIZE)
}

impl TaskUserRes {
    /// Create a new TaskUserRes (Task User Resource)
    pub fn new(
        process: Arc<ProcessControlBlock>,
        ustack_base: usize,
        alloc_user_stack: bool,
        alloc_trap_cx: bool,
    ) -> Self {
        let tid = process.inner_exclusive_access().alloc_tid();
        let task_user_res = Self {
            tid,
            ustack_base,
            process: Arc::downgrade(&process),
            alloc_user_stack,
            alloc_trap_cx
        };
        if alloc_user_stack {
            task_user_res.alloc_user_stack();
        }
        if alloc_trap_cx {
            task_user_res.alloc_trap_cx();
        }
        task_user_res
    }
    /// Allocate user resource for a task
    pub fn alloc_user_stack(&self) {
        let process = self.process.upgrade().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        let ustack_bottom = ustack_bottom_from_tid(self.ustack_base, self.tid);
        let ustack_top = ustack_bottom + USER_STACK_SIZE;
        process_inner.memory_set.insert_framed_area(
            ustack_bottom.into(),
            ustack_top.into(),
            MapPermission::R | MapPermission::W | MapPermission::U,
        );
    }
    /// Allocate user resource for a task
    pub fn alloc_trap_cx(&self) {
        let process = self.process.upgrade().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        let trap_cx_bottom = trap_cx_bottom_from_tid(self.tid);
        let trap_cx_top = trap_cx_bottom + PAGE_SIZE;
        process_inner.memory_set.insert_framed_area(
            trap_cx_bottom.into(),
            trap_cx_top.into(),
            MapPermission::R | MapPermission::W,
        );
    }
    /// Deallocate user resource for a task
    fn dealloc_user_stack(&self) {
        let process = self.process.upgrade().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        let ustack_bottom = ustack_bottom_from_tid(self.ustack_base, self.tid);
        let ustack_top = ustack_bottom + USER_STACK_SIZE;
        let ustack_bottom_va: VirtAddr = ustack_bottom.into();
        let ustack_top_va: VirtAddr = ustack_top.into();
        process_inner
            .memory_set
            .remove_framed_area(ustack_bottom_va.into(), ustack_top_va.into(), false);
    }
    /// Deallocate user resource for a task
    fn dealloc_trap_cx(&self) {
        let process = self.process.upgrade().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        let trap_cx_bottom = trap_cx_bottom_from_tid(self.tid);
        let trap_cx_top = trap_cx_bottom + PAGE_SIZE;
        let trap_cx_bottom_va: VirtAddr = trap_cx_bottom.into();
        let trap_cx_top_va: VirtAddr = trap_cx_top.into();
        process_inner
            .memory_set
            .remove_framed_area(trap_cx_bottom_va.into(), trap_cx_top_va.into(), false);
    }

    #[allow(unused)]
    /// alloc task id
    pub fn alloc_tid(&mut self) {
        self.tid = self
            .process
            .upgrade()
            .unwrap()
            .inner_exclusive_access()
            .alloc_tid();
    }
    /// dealloc task id
    pub fn dealloc_tid(&self) {
        let process = self.process.upgrade().unwrap();
        let mut process_inner = process.inner_exclusive_access();
        process_inner.dealloc_tid(self.tid);
    }
    /// The bottom usr vaddr (low addr) of the trap context for a task with tid
    pub fn trap_cx_user_va(&self) -> usize {
        trap_cx_bottom_from_tid(self.tid)
    }
    /// The physical page number(ppn) of the trap context for a task with tid
    pub fn trap_cx_ppn(&self) -> PhysPageNum {
        let process = self.process.upgrade().unwrap();
        let process_inner = process.inner_exclusive_access();
        let trap_cx_bottom_va: VirtAddr = trap_cx_bottom_from_tid(self.tid).into();
        process_inner
            .memory_set
            .translate(trap_cx_bottom_va.into())
            .unwrap()
            .ppn()
    }
    /// the bottom addr (low addr) of the user stack for a task
    pub fn ustack_base(&self) -> usize {
        self.ustack_base
    }
    /// the top addr (high addr) of the user stack for a task
    pub fn ustack_top(&self) -> usize {
        ustack_bottom_from_tid(self.ustack_base, self.tid) + USER_STACK_SIZE
    }
}

impl Drop for TaskUserRes {
    fn drop(&mut self) {
        self.dealloc_tid();
        if self.alloc_user_stack { self.dealloc_user_stack(); }
        if self.alloc_trap_cx { self.dealloc_trap_cx(); };
    }
}
