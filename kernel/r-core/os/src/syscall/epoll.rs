//! epoll 系统调用相关实现

use crate::fs::{Epoll, EpollEvent, File, OSFile, TimerFd};
use crate::mm::{PageTable, VirtAddr, translated_ref, translated_refmut};
use crate::syscall::errno::*;
use crate::task::{TaskControlBlock, TaskStatus, current_process, current_task, current_task_has_interrupting_signal, current_user_token, wakeup_task};
use crate::timer::{add_timer, get_time_us, remove_timer};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// epoll_create1 系统调用：创建 epoll 实例
pub fn sys_epoll_create1(flags: usize) -> isize {
    info!("sys_epoll_create1: flags {:#x}", flags);
    // 只允许 EPOLL_CLOEXEC (0x80000) 标志
    if flags & !0x80000 != 0 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    if flags & 0x80000 != 0 {
        inner.fd_flags[new_fd] |= 1;
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(Epoll::new()));
    inner.epoll_fds.insert(new_fd);
    new_fd as isize
}

/// epoll_ctl 系统调用：基础参数校验 + 简单注册跟踪
/// epoll_ctl(epfd, op, fd, event)
pub fn sys_epoll_ctl(epfd: usize, op: usize, fd: usize, event_ptr: *const u8) -> isize {
    info!("sys_epoll_ctl: epfd {}, op {}, fd {}, event {:?}", epfd, op, fd, event_ptr);
    const EPOLL_CTL_ADD: usize = 1;
    const EPOLL_CTL_DEL: usize = 2;
    const EPOLL_CTL_MOD: usize = 3;
    let process = current_process();
    // 在 inner 借用内完成基础校验并提取信息，提前释放 inner
    let (epfd_valid, fd_valid, fd_is_regular, is_epoll, same_fd) = {
        let inner = process.inner_exclusive_access();
        let epfd_valid = epfd < inner.fd_table.len() && inner.fd_table[epfd].is_some();
        let fd_valid = fd < inner.fd_table.len() && inner.fd_table[fd].is_some();
        let fd_is_regular = fd_valid
            && inner.fd_table[fd].as_ref().unwrap().as_any().downcast_ref::<OSFile>().is_some();
        let is_epoll = inner.epoll_fds.contains(&epfd);
        let same_fd = epfd == fd;
        (epfd_valid, fd_valid, fd_is_regular, is_epoll, same_fd)
    };
    if !epfd_valid || !fd_valid { return -EBADF; }
    if fd_is_regular { return -EPERM; }
    if !is_epoll { return -EINVAL; }
    if same_fd { return -EINVAL; }
    if op < EPOLL_CTL_ADD || op > EPOLL_CTL_MOD { return -EINVAL; }
    if event_ptr.is_null() { return -EFAULT; }
    // 从用户空间读取 epoll_event（12 bytes: 4 字节 events + 8 字节 data）
    let token = current_user_token();
    let ev_ref = translated_ref(token, event_ptr as *const EpollEvent);
    let events = ev_ref.events;
    let data = ev_ref.data;
    debug!("[epoll-ctl] pid={} epfd={} op={} fd={} events=0x{:x}", current_process().getpid(), epfd, op, fd, events);
    let mut inner = process.inner_exclusive_access();
    let ep_map = inner.epoll_regs.entry(epfd).or_insert_with(BTreeMap::new);
    let registered = ep_map.contains_key(&fd);
    match op {
        EPOLL_CTL_ADD => {
            if registered { return -EEXIST; }
            ep_map.insert(fd, EpollEvent { events, data });
            0
        }
        EPOLL_CTL_DEL => {
            if !registered { return -ENOENT; }
            ep_map.remove(&fd);
            0
        }
        EPOLL_CTL_MOD => {
            if !registered { return -ENOENT; }
            ep_map.insert(fd, EpollEvent { events, data });
            0
        }
        _ => -EINVAL
    }
}

/// 检查单个文件是否就绪，返回就绪的事件掩码。
fn check_file_ready(file: &Arc<dyn File + Send + Sync>, fd: usize) -> u32 {
    // Pipe：用缓冲区实际状态判断，避免空 pipe 被误报为可读
    if let Some(pipe) = file.as_any().downcast_ref::<crate::fs::Pipe>() {
        let mut ready = 0u32;
        if pipe.have_sth_to_read() { ready |= 0x001; } // EPOLLIN
        if pipe.have_sth_to_write() { ready |= 0x004; } // EPOLLOUT
        return ready;
    }
    // Socket：根据实际连接状态和缓冲区判断，避免误报导致 busy loop
    if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
        let inner = socket.inner.lock();
        let mut ready = 0u32;
        // 监听 socket 的 pending 连接同样属于可读事件。
        if !inner.rx_buffer.is_empty() || !inner.pending.is_empty() || inner.state == crate::fs::SocketState::Disconnected {
            ready |= 0x001;
        }
        // EPOLLOUT：TCP 需要已连接才可写；UDP/RAW bind 后即可写
        let writable = match inner.sock_type {
            1 => inner.state == crate::fs::SocketState::Connected, // SOCK_STREAM
            _ => inner.state != crate::fs::SocketState::Created,
        };
        if writable { ready |= 0x004; }
        return ready;
    }
    // EventFd：根据计数器值判断
    if let Some(efd) = file.as_any().downcast_ref::<crate::fs::EventFd>() {
        let mut ready = 0u32;
        let count = *efd.count.lock();
        debug!("[eventfd-ready-check] fd={} count={}", fd, count);
        if count > 0 { ready |= 0x001; } // EPOLLIN：计数器非零即可读
        if count < u64::MAX { ready |= 0x004; } // EPOLLOUT：未溢出即可写
        return ready;
    }
    // TimerFd：根据定时器到期状态判断
    if let Some(tfd) = file.as_any().downcast_ref::<TimerFd>() {
        let mut ready = 0u32;
        if tfd.readable() { ready |= 0x001; } // EPOLLIN：定时器到期
        if ready != 0 {
            debug!("[epoll] timerfd fd={} ready=0x{:x}", fd, ready);
        }
        return ready;
    }
    // 其他 fd 类型：用 File trait
    let mut ready = 0u32;
    if file.readable() { ready |= 0x001; } // EPOLLIN
    if file.writable() { ready |= 0x004; } // EPOLLOUT
    if ready != 0 {
        debug!("[epoll] fd={} ready=0x{:x} (File trait)", fd, ready);
    }
    ready
}

fn collect_ready(fd_map: &BTreeMap<usize, EpollEvent>) -> Vec<(usize, EpollEvent)> {
    let files = {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        fd_map.iter().filter_map(|(&fd, &event)| {
            inner.fd_table.get(fd).and_then(|file| file.clone()).map(|file| (fd, event, file))
        }).collect::<Vec<_>>()
    };
    let mut ready_list = Vec::new();
    for (fd, stored_ev, file) in files {
        let matched = stored_ev.events & check_file_ready(&file, fd);
        if matched != 0 {
            ready_list.push((fd, EpollEvent { events: matched, data: stored_ev.data }));
        }
    }
    ready_list
}

fn write_ready_events(events_ptr: *const u8, maxevents: usize, ready_list: &[(usize, EpollEvent)]) -> isize {
    let count = core::cmp::min(ready_list.len(), maxevents);
    let token = current_user_token();
    for (i, (_, event)) in ready_list.iter().take(count).enumerate() {
        let dst = (events_ptr as usize + i * core::mem::size_of::<EpollEvent>()) as *mut EpollEvent;
        *translated_refmut(token, dst) = *event;
    }
    count as isize
}

fn for_each_registered_socket(fd_map: &BTreeMap<usize, EpollEvent>, mut callback: impl FnMut(&crate::fs::Socket)) -> bool {
    let process = current_process();
    let files = {
        let inner = process.inner_exclusive_access();
        fd_map.keys().filter_map(|fd| inner.fd_table.get(*fd).and_then(|file| file.clone())).collect::<Vec<_>>()
    };
    let mut all_sockets = true;
    for file in files {
        if let Some(socket) = file.as_any().downcast_ref::<crate::fs::Socket>() {
            callback(socket);
        } else {
            all_sockets = false;
        }
    }
    all_sockets
}

fn register_socket_waiters(fd_map: &BTreeMap<usize, EpollEvent>, task: &Arc<TaskControlBlock>) -> bool {
    for_each_registered_socket(fd_map, |socket| socket.inner.lock().register_poll_waiter(task))
}

fn unregister_socket_waiters(fd_map: &BTreeMap<usize, EpollEvent>, task: &Arc<TaskControlBlock>) {
    for_each_registered_socket(fd_map, |socket| socket.inner.lock().unregister_poll_waiter(task));
}

/// epoll_pwait 系统调用（stub）
/// epoll_pwait 系统调用：基础参数校验
pub fn sys_epoll_pwait(epfd: usize, events_ptr: *const u8, maxevents: usize, timeout: isize) -> isize {
    trace!("sys_epoll_pwait: Process {} epfd {} maxevents {} timeout {}", current_process().getpid(), epfd, maxevents, timeout);
    // 基础参数校验
    {
        let process = current_process();
        let inner = process.inner_exclusive_access();
        if epfd >= inner.fd_table.len() || inner.fd_table[epfd].is_none() {
            return -EBADF;
        }
    }
    if !current_process().inner_exclusive_access().epoll_fds.contains(&epfd) { return -EINVAL; }
    if maxevents == 0 || maxevents > 4096 { return -EINVAL; }
    if events_ptr.is_null() { return -EFAULT; }
    {
        let page_table = PageTable::from_token(current_user_token());
        let va = VirtAddr::from(events_ptr as usize);
        match page_table.translate(va.floor()) {
            Some(pte) if pte.is_valid() && pte.writable() => {}
            _ => return -EFAULT,
        }
    }
    // 检查是否有就绪的 fd
    let fd_map = current_process()
        .inner_exclusive_access()
        .epoll_regs
        .get(&epfd)
        .cloned()
        .unwrap_or_default();

    let ready_list = collect_ready(&fd_map);

    if !ready_list.is_empty() {
        // 有就绪事件，写回用户空间
        return write_ready_events(events_ptr, maxevents, &ready_list);
    }

    // 无就绪事件，按 timeout 休眠（循环检查直到有事件或超时）
    let deadline_us: Option<usize> = if timeout > 0 {
        Some(get_time_us() + timeout as usize * 1000)
    } else if timeout == -1 {
        None // 无限等待
    } else if timeout == 0 {
        return 0; // 非阻塞，直接返回
    } else {
        return -EINVAL;
    };

    let task = current_task().unwrap();
    loop {
        let fd_map = current_process()
            .inner_exclusive_access()
            .epoll_regs
            .get(&epfd)
            .cloned()
            .unwrap_or_default();
        let ready_list = collect_ready(&fd_map);
        if !ready_list.is_empty() {
            return write_ready_events(events_ptr, maxevents, &ready_list);
        }

        // 检查超时
        if let Some(deadline) = deadline_us {
            if get_time_us() >= deadline {
                return 0;
            }
        }

        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        let all_sockets = register_socket_waiters(&fd_map, &task);

        // 注册完成后复查，覆盖首次扫描后、注册 waiter 前发生的事件。
        if !collect_ready(&fd_map).is_empty() {
            wakeup_task(task.clone());
        }

        let expire = match deadline_us {
            Some(deadline) if all_sockets => Some(deadline),
            Some(deadline) => Some(core::cmp::min(deadline, get_time_us() + 50_000)),
            None if all_sockets => None,
            None => Some(get_time_us() + 50_000),
        };
        if let Some(expire) = expire {
            add_timer(expire, task.clone());
        }
        crate::task::block_current_and_run_next_if_blocking();
        if expire.is_some() {
            remove_timer(task.clone());
        }
        unregister_socket_waiters(&fd_map, &task);
        log::debug!("[epoll-wake] pid={} epfd={} now_us={}", current_process().getpid(), epfd, get_time_us());
        if current_task_has_interrupting_signal() {
            debug!(
                "[epoll_pwait] interrupted by signal: pid={} tid={} epfd={}",
                current_process().getpid(),
                current_task().map(|t| t.tid).unwrap_or(usize::MAX),
                epfd,
            );
            return -EINTR;
        }

        // 醒来后循环回去检查 fd 状态
    }
}
