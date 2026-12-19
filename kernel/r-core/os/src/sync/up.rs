//! Safe Cell for uniprocessor（single cpu core）
//!
//! UPSafeCell is used to wrap a static data structure which can access safely.
//!
//! NOTICE: We should only use it in environment with uniprocessor（single cpu core）, and the kernel can not support task preempting in kernel mode （or trap in kernel mode）.

use crate::cpu::{pop_off, push_off};
use core::cell::{RefCell, RefMut, UnsafeCell};
use core::hint::spin_loop;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

/// Wrap a static data structure inside it so that we are
/// able to access it without any `unsafe`.
///
/// We should only use it in uniprocessor.
///
/// In order to get mutable reference of inner data, call
/// `exclusive_access`.
pub struct UPSafeCell<T> {
    /// inner data
    inner: RefCell<T>,
}

unsafe impl<T> Sync for UPSafeCell<T> {}

impl<T> UPSafeCell<T> {
    /// User is responsible to guarantee that inner struct is only used in
    /// uniprocessor.
    pub unsafe fn new(value: T) -> Self {
        Self {
            inner: RefCell::new(value),
        }
    }
    /// Panic if the data has been borrowed.
    pub fn exclusive_access(&self) -> RefMut<'_, T> {
        match self.inner.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => {
                error!(
                    "last_syscall_id={}",
                    crate::syscall::LAST_SYSCALL_ID.load(core::sync::atomic::Ordering::Relaxed)
                );
                panic!(
                    "[UPSafeCell<{}>] already borrowed: BorrowMutError",
                    core::any::type_name::<T>()
                );
            }
        }
    }
    /// Try to get exclusive access, return None if already borrowed
    pub fn try_exclusive_access(&self) -> Option<RefMut<'_, T>> {
        self.inner.try_borrow_mut().ok()
    }
}

/// A basic spinlock for data shared across harts.
///
/// 使用 cache-line 对齐（128 字节）防止相邻 SpinLock 实例的
/// `locked` 字段落同一 cache line 造成假共享。
#[repr(align(128))]
pub struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T> SpinLock<T> {
    /// Create a new spinlock.
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Acquire the lock with exponential backoff.
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        push_off();
        while self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            let mut backoff: u32 = 1;
            while self.locked.load(Ordering::Relaxed) {
                for _ in 0..backoff {
                    spin_loop();
                }
                backoff = backoff.saturating_mul(2).min(1024);
            }
        }
        SpinLockGuard {
            lock: self,
            _marker: PhantomData,
        }
    }

    /// Try acquiring the lock.
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        push_off();
        match self.locked.compare_exchange(
            false, 
            true, 
            Ordering::Acquire, 
            Ordering::Relaxed
        ) {
            Ok(_) => Some(SpinLockGuard {
                lock: self,
                _marker: core::marker::PhantomData,
            }),
            Err(_) => {
                pop_off();
                None
            }
        }
    }
}

/// Guard returned by [`SpinLock::lock`].
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    _marker: PhantomData<&'a mut T>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        pop_off();
    }
}
