//! timerfd —— 真正的定时器文件描述符
//!
//! 替换之前的 DummyFile 空壳，提供完整 timerfd 语义：
//! - timerfd_create: 创建定时器 fd
//! - timerfd_settime: 设定超时时间并注册内核定时器
//! - read: 返回到期次数并清零
//! - epoll/ppoll: 到期时报告可读

use super::File;
use crate::mm::UserBuffer;
use crate::sync::SpinLock;
use crate::timer::get_time_us;

/// TimerFd 文件类型
pub struct TimerFd {
    /// 累计到期次数（read 时读取并清零）
    pub count: SpinLock<u64>,
    /// 下次到期时间（微秒，0=未设定时器）
    pub deadline_us: SpinLock<usize>,
    /// 间隔（微秒，0=单次触发）
    pub interval_us: SpinLock<usize>,
}

unsafe impl Send for TimerFd {}
unsafe impl Sync for TimerFd {}

impl TimerFd {
    /// 创建新的 timerfd
    pub fn new() -> Self {
        Self {
            count: SpinLock::new(0),
            deadline_us: SpinLock::new(0),
            interval_us: SpinLock::new(0),
        }
    }
}

impl File for TimerFd {
    /// timerfd 只有到期后才可读
    fn readable(&self) -> bool {
        let deadline = *self.deadline_us.lock();
        deadline > 0 && get_time_us() >= deadline
    }

    fn writable(&self) -> bool {
        true
    }

    /// 读取到期次数，返回 u64 小端序 8 字节
    fn read(&self, mut buf: UserBuffer) -> usize {
        let now = get_time_us();
        let mut deadline = *self.deadline_us.lock();
        let interval = *self.interval_us.lock();
        let mut count = *self.count.lock();

        // 累计所有到期的次数
        while deadline > 0 && now >= deadline {
            count += 1;
            if interval > 0 {
                deadline += interval;
            } else {
                deadline = 0;
                break;
            }
        }

        *self.deadline_us.lock() = deadline;
        *self.count.lock() = 0;

        if count == 0 {
            return 0;
        }

        let val_bytes = count.to_ne_bytes();
        let mut copied = 0;
        for slice in buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), 8 - copied);
            if to_copy == 0 { break; }
            slice[..to_copy].copy_from_slice(&val_bytes[copied..copied + to_copy]);
            copied += to_copy;
        }
        copied
    }

    fn write(&self, _buf: UserBuffer) -> usize {
        0
    }

    fn write_any(&self, _buf: &[u8]) -> usize {
        0
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

