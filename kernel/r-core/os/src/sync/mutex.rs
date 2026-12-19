//! Mutex (spin-like and blocking(sleep))

use super::SpinLock;
use crate::task::TaskControlBlock;
use crate::task::{block_current_and_run_next, suspend_current_and_run_next};
use crate::task::{current_task, wakeup_task};
use alloc::{collections::VecDeque, sync::Arc};

/// Mutex trait
pub trait Mutex: Sync + Send {
    /// Lock the mutex
    fn lock(&self);
    /// Unlock the mutex
    fn unlock(&self);
    /// Check if the mutex is locked
    fn is_locked(&self) -> bool;
    /// Get the owner of the mutex, return None if the mutex is not locked
    fn get_owner(&self) -> Option<usize>;
}

/// Spinlock Mutex struct
pub struct MutexSpin {
    locked: SpinLock<bool>,
    owner_id: SpinLock<Option<usize>>,
}

impl MutexSpin {
    /// Create a new spinlock mutex
    pub fn new() -> Self {
        Self {
            locked: SpinLock::new(false),
            owner_id: SpinLock::new(None),
        }
    }
}

impl Mutex for MutexSpin {
    /// Lock the spinlock mutex
    fn lock(&self) {
        trace!("kernel: MutexSpin::lock");
        loop {
            let mut locked = self.locked.lock();
            if *locked {
                drop(locked);
                suspend_current_and_run_next();
                continue;
            } else {
                *locked = true;
                *self.owner_id.lock() = Some(current_task().unwrap().inner_exclusive_access().res.as_ref().unwrap().tid);
                return;
            }
        }
    }

    fn unlock(&self) {
        trace!("kernel: MutexSpin::unlock");
        let mut locked = self.locked.lock();
        *locked = false;
        *self.owner_id.lock() = None;
    }

    fn is_locked(&self) -> bool {
        *self.locked.lock()
    }

    fn get_owner(&self) -> Option<usize> {
        *self.owner_id.lock()
    }
}

/// Blocking Mutex struct
pub struct MutexBlocking {
    inner: SpinLock<MutexBlockingInner>,
}

pub struct MutexBlockingInner {
    locked: bool,
    wait_queue: VecDeque<Arc<TaskControlBlock>>,
    owner_id: Option<usize>,
}

impl MutexBlocking {
    /// Create a new blocking mutex
    pub fn new() -> Self {
        trace!("kernel: MutexBlocking::new");
        Self {
            inner: SpinLock::new(MutexBlockingInner {
                locked: false,
                wait_queue: VecDeque::new(),
                owner_id: None,
            })
        }
    }
}

impl Mutex for MutexBlocking {
    /// lock the blocking mutex
    fn lock(&self) {
        trace!("kernel: MutexBlocking::lock");
        let mut mutex_inner = self.inner.lock();
        if mutex_inner.locked {
            mutex_inner.wait_queue.push_back(current_task().unwrap());
            drop(mutex_inner);
            block_current_and_run_next();
        } else {
            mutex_inner.locked = true;
            mutex_inner.owner_id = Some(current_task().unwrap().inner_exclusive_access().res.as_ref().unwrap().tid);
        }
    }

    /// unlock the blocking mutex
    fn unlock(&self) {
        trace!("kernel: MutexBlocking::unlock");
        let mut mutex_inner = self.inner.lock();
        assert!(mutex_inner.locked);
        mutex_inner.owner_id = None;
        if let Some(waking_task) = mutex_inner.wait_queue.pop_front() {
            wakeup_task(waking_task);
        } else {
            mutex_inner.locked = false;
        }
    }

    /// check if the blocking mutex is locked
    fn is_locked(&self) -> bool {
        self.inner.lock().locked
    }

    /// get owner_id
    fn get_owner(&self) -> Option<usize> {
        self.inner.lock().owner_id
    }
}
