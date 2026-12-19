//! epoll 相关的实现

use crate::fs::File;
use crate::sync::UPSafeCell;
use crate::mm::UserBuffer;
use crate::timer::TIMERFD_FDS;
use alloc::collections::btree_set::BTreeSet;

/// epoll_event 结构体（与 Linux ABI 兼容）
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EpollEvent {
    /// 事件类型（EPOLLIN/EPOLLOUT 等）
    pub events: u32,
    /// 用户数据
    pub data: u64,
}

/// epoll 实例结构体
pub struct Epoll {
    /// 注册的 fd 集合
    pub regs: UPSafeCell<BTreeSet<usize>>,
}

impl Epoll {
    /// 创建新的 epoll 实例
    pub fn new() -> Self {
        Epoll {
            regs: unsafe { UPSafeCell::new(BTreeSet::new()) },
        }
    }
}

impl File for Epoll {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { false }
    fn read(&self, mut _buf: UserBuffer) -> usize { 0 }
    fn write(&self, buf: UserBuffer) -> usize { buf.len() }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// close 时清理当前进程的 epoll 注册状态（per-process，避免子进程 close 误删父进程注册）
pub fn epoll_close_cleanup(fd: usize) {
    let process = crate::task::current_process();
    let mut inner = process.inner_exclusive_access();
    // fd 本身是 epoll 实例 → 移除整个条目
    inner.epoll_fds.remove(&fd);
    inner.epoll_regs.remove(&fd);
    // fd 注册在其他 epoll 实例中 → 从注册列表移除
    for (_epfd, fds) in inner.epoll_regs.iter_mut() {
        fds.remove(&fd);
    }
    let mut timerfd_fds = TIMERFD_FDS.lock();
    timerfd_fds.remove(&fd);
}
