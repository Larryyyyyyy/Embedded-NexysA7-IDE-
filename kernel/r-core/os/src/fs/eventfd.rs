//! eventfd 实现 —— 线程间通知用的计数器

use super::File;
use crate::{mm::UserBuffer, sync::SpinLock};

/// eventfd：64 位计数器，read 读取并清零，write 累加
pub struct EventFd {
    /// 64 位计数器（epoll 就绪判断需要读取）
    pub count: SpinLock<u64>,
}

impl EventFd {
    /// 创建 eventfd，初始值 initval
    pub fn new(initval: u64) -> Self {
        Self { count: SpinLock::new(initval) }
    }
}

impl File for EventFd {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let count = self.count.lock();
        if *count == 0 {
            return 0;
        }
        let val_bytes = count.to_ne_bytes();
        drop(count);
        let mut copied = 0;
        for slice in buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), 8 - copied);
            if to_copy == 0 { break; }
            slice[..to_copy].copy_from_slice(&val_bytes[copied..copied + to_copy]);
            copied += to_copy;
        }
        if copied >= 8 {
            let mut count = self.count.lock();
            *count = 0;
        }
        copied
    }
    fn write(&self, buf: UserBuffer) -> usize {
        let mut total: u64 = 0;
        for slice in buf.buffers.iter() {
            let mut val_bytes = [0u8; 8];
            let to_copy = core::cmp::min(slice.len(), 8);
            val_bytes[..to_copy].copy_from_slice(&slice[..to_copy]);
            total = total.wrapping_add(u64::from_ne_bytes(val_bytes));
        }
        let mut count = self.count.lock();
        *count += total;
        info!("[eventfd-write] pid={} total={} count_now={}", crate::task::current_process().getpid(), total, *count);
        buf.len()
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}
