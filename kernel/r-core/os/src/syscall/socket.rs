//! socket 系统调用相关实现

use crate::task::{current_process, current_task, current_user_token, block_current_and_run_next_if_blocking, wakeup_task, TaskStatus};
use crate::mm::{translated_refmut, translated_ref, UserBuffer};
use crate::syscall::errno::*;
use crate::fs::{
    CmsgHdr, IoVec, MsgHdr, SockAddrIn, SockAddrAlg, SockAddrIn6, Socket, SocketState,
    SOCK_STREAM, SOCK_SEQPACKET, SOCK_DGRAM, SOCK_RAW,
    deliver_to_raw_sockets, icmp6_filter_block, is_valid_salg_name, socket_connect, try_deliver_to_dgram
};
use alloc::{sync::Arc, vec::Vec, vec};

/// socket 系统调用：创建 socket 并返回 fd
pub fn sys_socket(domain: usize, sock_type: usize, protocol: usize) -> isize {
    trace!("sys_socket: process {} domain = {}, sock_type = {}, protocol = {}", current_process().getpid(), domain, sock_type, protocol);
    const AF_UNIX: usize = 1;
    const AF_INET: usize = 2;
    const AF_INET6: usize = 10;
    const AF_ALG: usize = 38;
    const SOCK_NONBLOCK: usize = 0x800;
    const SOCK_CLOEXEC: usize = 0x80000;
    if domain != AF_UNIX && domain != AF_INET && domain != AF_INET6 && domain != AF_ALG {
        return -EAFNOSUPPORT;
    }
    // todo存在更高的位表示诸如阻塞/非阻塞等
    let is_nonblock = sock_type & SOCK_NONBLOCK != 0;
    let is_cloexec = sock_type & SOCK_CLOEXEC != 0;
    let sock_type = sock_type & 0xf;
    if sock_type != SOCK_STREAM && sock_type != SOCK_DGRAM && sock_type != SOCK_RAW && sock_type != SOCK_SEQPACKET {
        return -EPROTONOSUPPORT;
    }
    let socket = Socket::new(domain, sock_type, protocol, !is_nonblock);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[fd] = Some(Arc::new(socket));
    if is_cloexec {
        inner.fd_flags[fd] |= 1;
    }
    trace!("sys_socket: allocated fd = {}", fd);
    fd as isize
}

/// socketpair 系统调用：创建一对已连接的 socket
pub fn sys_socketpair(domain: usize, _sock_type: usize, _protocol: usize, sv: *mut u32) -> isize {
    trace!("sys_socketpair: process {} domain = {}, sock_type = {}, protocol = {}", current_process().getpid(), domain, _sock_type, _protocol);
    let s1 = Socket::new(domain, 1, 0, true);
    let s2 = Socket::new(domain, 1, 0, true);
    // 互连 s1 ↔ s2
    {
        let mut inner1 = s1.inner.lock();
        let mut inner2 = s2.inner.lock();
        inner1.state = SocketState::Connected;
        inner1.peer = Some(alloc::sync::Arc::downgrade(&s2.inner));
        inner2.state = SocketState::Connected;
        inner2.peer = Some(alloc::sync::Arc::downgrade(&s1.inner));
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let fd1 =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[fd1] = Some(alloc::sync::Arc::new(s1));
    let fd2 =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    inner.fd_table[fd2] = Some(alloc::sync::Arc::new(s2));
    drop(inner);
    if !sv.is_null() {
        let token = current_user_token();
        let process2 = current_process();
        let mut inner2 = process2.inner_exclusive_access();
        if inner2.memory_set.translated_byte_buffer(sv as *const u8, 8, 1).is_empty() {
            return -EFAULT;
        }
        drop(inner2);
        let arr: &mut [u32; 2] = translated_refmut(token, sv as *mut [u32; 2]);
        arr[0] = fd1 as u32;
        arr[1] = fd2 as u32;
    }
    0
}

/// bind 系统调用：绑定地址到 socket
pub fn sys_bind(fd: usize, addr: *const u8, addrlen: usize) -> isize {
    trace!("sys_bind: process {} fd = {}, addrlen = {}", current_process().getpid(), fd, addrlen);
    const AF_UNIX: u16 = 1;
    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 10;
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    {
        let process_b = current_process();
        let mut inner_b = process_b.inner_exclusive_access();
        inner_b.memory_set.translated_byte_buffer(addr, addrlen, 0);
    }
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if addrlen == 110 {
        // unix stub
        let token = current_user_token();
        let sockaddr = translated_ref(token, addr as *const SockAddrIn);
        trace!("sys_bind: addr = {:?}, port = {}", sockaddr.sin_addr, sockaddr.sin_port);
        if sockaddr.sin_family != AF_UNIX {
            return -EAFNOSUPPORT;
        }
        return -EAFNOSUPPORT;
    } else if addrlen == core::mem::size_of::<SockAddrIn>() {
        let token = current_user_token();
        let sockaddr = translated_ref(token, addr as *const SockAddrIn);
        trace!("sys_bind: addr = {:?}, port = {}", sockaddr.sin_addr, sockaddr.sin_port);
        if sockaddr.sin_family != AF_INET {
            return -EAFNOSUPPORT;
        }
        // 非本地地址（允许 0.0.0.0、127.0.0.1，以及 Nexys A7 真实网卡 IP）
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        let is_local = sockaddr.sin_addr == [0, 0, 0, 0]
            || sockaddr.sin_addr == [127, 0, 0, 1]
            || sockaddr.sin_addr == crate::net::local_ip();
        #[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
        let is_local = sockaddr.sin_addr == [0, 0, 0, 0] || sockaddr.sin_addr == [127, 0, 0, 1];
        if sockaddr.sin_family == AF_INET && !is_local {
            return -EADDRNOTAVAIL;
        }
        socket.bind(sockaddr.sin_port)
    } else if addrlen == core::mem::size_of::<SockAddrIn6>() {
        let token = current_user_token();
        let sockaddr = translated_ref(token, addr as *const SockAddrIn6);
        trace!("sys_bind: addr = {:?}, port = {}", sockaddr.sin6_addr, sockaddr.sin6_port);
        if sockaddr.sin6_family != AF_INET6 {
            return -EAFNOSUPPORT;
        }
        let is_local = sockaddr.sin6_addr == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1] || sockaddr.sin6_addr == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        if sockaddr.sin6_family == AF_INET6 && !is_local {
            return -EADDRNOTAVAIL;
        }
        socket.bind(sockaddr.sin6_port)
    } else if addrlen == core::mem::size_of::<SockAddrAlg>() {
        let token = current_user_token();
        let sockaddr = translated_ref(token, addr as *const SockAddrAlg);
        trace!("sys_bind: salg_name = {}, salg_type = {}", core::str::from_utf8(&sockaddr.salg_name).unwrap_or("<invalid utf8>"), core::str::from_utf8(&sockaddr.salg_type).unwrap_or("<invalid utf8>"));
        let salg_name = core::str::from_utf8(&sockaddr.salg_name).unwrap_or("<invalid utf8>");
        if !is_valid_salg_name(salg_name) {
            return -2;
        }
        0
        // socket.bind(port)
    } else {
        -EINVAL
    }
}

/// listen 系统调用：标记 socket 为监听状态
pub fn sys_listen(fd: usize, _backlog: usize) -> isize {
    trace!("sys_listen: process {} fd = {}, backlog = {}", current_process().getpid(), fd, _backlog);
    let process = current_process();
    let  inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    socket.listen()
}

/// accept / accept4 系统调用
pub fn sys_accept(fd: usize, addr: *mut u8, addrlen: *mut u32, flags: usize) -> isize {
    trace!("sys_accept: process {} fd = {}, flags = {}", current_process().getpid(), fd, flags);
    const SOCK_NONBLOCK: usize = 0x800;
    const SOCK_CLOEXEC: usize = 0x80000;
    let process = current_process();
    let is_nonblock = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        if inner.fd_flags[fd] & crate::task::O_PATH_FD_FLAG != 0 {
            return -EBADF;
        }
        (flags & SOCK_NONBLOCK != 0) || (inner.fd_flags[fd] & 0x800 != 0)
    };
    loop {
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        crate::net::poll();
        let  inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        let file = inner.fd_table[fd].clone().unwrap();
        drop(inner);
        let socket = match file.as_any().downcast_ref::<Socket>() {
            Some(s) => s,
            None => return -ENOTSOCK,
        };
        let task = current_task().unwrap();
        let accept_result = {
            let mut socket_inner = socket.inner.lock();
            if socket_inner.state != SocketState::Listening {
                return -EINVAL;
            }
            match socket_inner.pending.pop_front() {
                Some(peer_inner) => Some(Socket { inner: peer_inner }),
                None if is_nonblock => return -EAGAIN,
                None => {
                    socket_inner.register_accept_waiter(&task);
                    task.inner_exclusive_access().task_status = TaskStatus::Blocking;
                    None
                }
            }
        };
        match accept_result {
            Some(new_socket) => {
                let mut inner = process.inner_exclusive_access();
                let new_fd =  match inner.alloc_fd() {
                    Some(fd) => fd,
                    None => return -EMFILE,
                };
                if flags & SOCK_CLOEXEC != 0 {
                    inner.fd_flags[new_fd] |= 1;
                }
                if flags & SOCK_NONBLOCK != 0 {
                    inner.fd_flags[new_fd] |= 0x800;
                }
                let (peer_ip, peer_port) = {
                    let si = new_socket.inner.lock();
                    (si.remote_ip, si.remote_port)
                };
                inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(new_socket));
                debug!("[accept] pid={} server_fd={} -> new_fd={}", current_process().getpid(), fd, new_fd);
                let token = inner.get_user_token();
                if !addr.is_null() {
                    if inner.memory_set.translated_byte_buffer(addr, core::mem::size_of::<SockAddrIn>(), 1).is_empty() {
                        return -EFAULT;
                    }
                    let saddr: &mut SockAddrIn = translated_refmut(token, addr as *mut SockAddrIn);
                    saddr.sin_family = 2;
                    saddr.sin_port = peer_port;
                    saddr.sin_addr = peer_ip;
                    saddr.sin_zero = [0; 8];
                }
                if !addrlen.is_null() {
                    if inner.memory_set.translated_byte_buffer(addrlen as *const u8, core::mem::size_of::<u32>(), 1).is_empty() {
                        return -EFAULT;
                    }
                    *translated_refmut(token, addrlen) = core::mem::size_of::<SockAddrIn>() as u32;
                }
                return new_fd as isize;
            }
            None => {
                block_current_and_run_next_if_blocking();
                if task.has_pending_signals() {
                    return -EINTR;
                }
            }
        }
    }
}

/// connect 系统调用：连接到监听 socket
pub fn sys_connect(fd: usize, addr: *const u8, _addrlen: usize) -> isize {
    trace!("sys_connect: process {} fd = {}, addrlen = {}", current_process().getpid(), fd, _addrlen);
    let process = current_process();
    let  inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    {
        let process_c = current_process();
        let mut inner_c = process_c.inner_exclusive_access();
        if inner_c.memory_set.translated_byte_buffer(addr, core::mem::size_of::<SockAddrIn>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    let token = current_user_token();
    let sockaddr: &SockAddrIn = translated_ref(token, addr as *const SockAddrIn);
    trace!("sys_connect: addr = {:?}, port = {}", sockaddr.sin_addr, sockaddr.sin_port);
    debug!("[connect] pid={} fd={} -> port={}", current_process().getpid(), fd, sockaddr.sin_port);
    let sock_inner = socket.inner.lock();
    let sock_type = sock_inner.sock_type;
    drop(sock_inner);
    match sock_type {
        SOCK_STREAM => {
            socket_connect(socket, sockaddr.sin_port)
        }
        SOCK_DGRAM => {
            socket_connect(socket, sockaddr.sin_port)
        }
        SOCK_RAW => {
            0
        }
        _ => -EINVAL
    }
}

/// getsockname 系统调用：获取 socket 本地地址
pub fn sys_getsockname(fd: usize, addr: *mut u8, addrlen: *mut u32) -> isize {
    trace!("sys_getsockname: process {} fd {} addr {} addrlen {}", current_process().getpid(), fd, addr as usize, addrlen as usize);
    const AF_INET: u16 = 2;
    const AF_INET6: u16 = 10;
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if addr.is_null() || addrlen.is_null() {
        return -EFAULT;
    }
    // 校验 addrlen 可读并检查值
    let addrlen_check = inner.memory_set.translated_byte_buffer(addrlen as *const u8, 4, 0);
    if addrlen_check.iter().map(|s| s.len()).sum::<usize>() < 4 {
        return -EFAULT;
    }
    let slen = {
        let mut bytes = [0u8; 4];
        let mut off = 0;
        for s in &addrlen_check {
            let n = core::cmp::min(s.len(), 4 - off);
            bytes[off..off + n].copy_from_slice(&s[..n]);
            off += n;
            if off >= 4 { break; }
        }
        u32::from_ne_bytes(bytes) as usize
    };
    if slen < core::mem::size_of::<SockAddrIn>() {
        return -EINVAL;
    }
    // 校验 addr 可写
    let addr_w = inner.memory_set.translated_byte_buffer(addr, 28, 1);
    if addr_w.iter().map(|s| s.len()).sum::<usize>() < core::mem::size_of::<SockAddrIn>() {
        return -EFAULT;
    }
    // 校验 addrlen 合法
    let addr_lenw = inner.memory_set.translated_byte_buffer(addrlen as *const u8, core::mem::size_of::<u32>(), 1);
    if addr_lenw.is_empty() {
        return -EFAULT;
    }
    let domain = socket.inner.lock().domain;
    if domain == AF_INET as usize {
        let saddr: &mut SockAddrIn = translated_refmut(token, addr as *mut SockAddrIn);
        saddr.sin_family = AF_INET;
        saddr.sin_port = socket.local_port();
        saddr.sin_addr = [127, 0, 0, 1];
        saddr.sin_zero = [0; 8];
        *translated_refmut(token, addrlen) = core::mem::size_of::<SockAddrIn>() as u32;
    }
    else if domain == AF_INET6 as usize {
        let saddr: &mut SockAddrIn6 = translated_refmut(token, addr as *mut SockAddrIn6);
        saddr.sin6_family = AF_INET6;
        saddr.sin6_port = socket.local_port();
        saddr.sin6_flowinfo = 0;
        saddr.sin6_addr = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        saddr.sin6_scope_id = 0;
        *translated_refmut(token, addrlen) = core::mem::size_of::<SockAddrIn6>() as u32;
    }
    0
}

/// getpeername 系统调用：获取 socket 对端地址
pub fn sys_getpeername(fd: usize, addr: *mut u8, addrlen: *mut u32) -> isize {
    trace!("sys_getpeername: process {} fd = {}", current_process().getpid(), fd);
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if addr.is_null() || addrlen.is_null() {
        return -EFAULT;
    }
    // 校验 addrlen 可读并检查值
    let addrlen_check = inner.memory_set.translated_byte_buffer(addrlen as *const u8, 4, 0);
    if addrlen_check.iter().map(|s| s.len()).sum::<usize>() < 4 {
        return -EFAULT;
    }
    let mut bytes = [0u8; 4];
    let mut off = 0;
    for s in &addrlen_check {
        let n = core::cmp::min(s.len(), 4 - off);
        bytes[off..off + n].copy_from_slice(&s[..n]);
        off += n;
        if off >= 4 { break; }
    }
    let slen = u32::from_ne_bytes(bytes) as usize;
    if slen < core::mem::size_of::<SockAddrIn>() {
        return -EINVAL;
    }
    // 校验 addr 可写
    let addr_w = inner.memory_set.translated_byte_buffer(addr, 28, 1);
    if addr_w.iter().map(|s| s.len()).sum::<usize>() < core::mem::size_of::<SockAddrIn>() {
        return -EFAULT;
    }
    match socket.peer_port() {
        Ok(sin_port) => {
            let saddr: &mut SockAddrIn = translated_refmut(token, addr as *mut SockAddrIn);
            saddr.sin_family = 2; // AF_INET
            saddr.sin_port = sin_port;
            saddr.sin_addr = [127, 0, 0, 1];
            saddr.sin_zero = [0; 8];
            *translated_refmut(token, addrlen) = core::mem::size_of::<SockAddrIn>() as u32;
            0
        },
        Err(errno) => {
            errno
        },
    }
}

/// setsockopt 系统调用
pub fn sys_setsockopt(fd: usize, level: usize, optname: usize, optval: *const u8, optlen: u32) -> isize {
    trace!("sys_setsockopt: process {} fd = {}, level = {}, optname = {}, optlen = {}", current_process().getpid(), fd, level, optname, optlen);
    const _SOL_IP: usize = 0;
    const SOL_SOCKET: usize = 1;
    const SO_REUSEADDR: usize = 2;
    const SO_SNDBUF: usize = 7;
    const SO_RCVBUF: usize = 8;
    const IPPROTO_IP: usize = 0;
    const IPPROTO_IPV6: usize = 41;
    const IPPROTO_ICMPV6: usize = 58;
    const ICMP6_FILTER: usize = 1;
    const IPV6_2292PKTINFO: usize = 2;
    const IPV6_2292HOPOPTS: usize = 3;
    const IPV6_2292DSTOPTS: usize = 4;
    const IPV6_2292RTHDR: usize = 5;
    const IPV6_CHECKSUM: usize = 7;
    const IPV6_2292HOPLIMIT: usize = 8;
    const IPV6_V6ONLY: usize = 26;
    const IP_ADD_MEMBERSHIP: usize = 35;
    const IP_DROP_MEMBERSHIP: usize = 36;
    const MCAST_JOIN_GROUP: usize = 42;
    const _MCAST_BLOCK_SOURCE: usize = 43;
    const _MCAST_UNBLOCK_SOURCE: usize = 44;
    const MCAST_LEAVE_GROUP: usize = 45;
    const _MCAST_JOIN_SOURCE_GROUP: usize = 46;
    const _MCAST_LEAVE_SOURCE_GROUP: usize = 47;
    const _MCAST_MSFILTER: usize = 48;
    const IPV6_RECVPKTINFO: usize = 49;
    const IPV6_RECVHOPLIMIT: usize = 51;
    const IPV6_RECVHOPOPTS: usize = 53;
    const IPV6_RECVRTHDR: usize = 56;
    const IPV6_RECVDSTOPTS: usize = 58;
    const IPV6_RECVTCLASS: usize = 66;
    let token = current_user_token();
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    if !optval.is_null() {
        let process_so = current_process();
        let mut inner_so = process_so.inner_exclusive_access();
        if inner_so.memory_set.translated_byte_buffer(optval, optlen as usize, 0).is_empty() {
            return -EFAULT;
        }
    }
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if level == SOL_SOCKET {
        match optname {
            SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF => {
                return 0;
            }
            _ => {
                return 0;
            }
        }
    }
    // IPV6_CHECKSUM：记录校验和偏移，校验 2 字节对齐
    if level == IPPROTO_IPV6 && optname == IPV6_CHECKSUM {
        if optval.is_null() || optlen < 4 {
            return -EINVAL;
        }
        let offset = *translated_ref(token, optval as *const i32) as usize;
        // 校验和字段必须 16 位对齐（偶数偏移）
        if offset % 2 != 0 {
            return -EINVAL;
        }
        let mut sock_inner = socket.inner.lock();
        sock_inner.ipv6_checksum_offset = Some(offset);
        return 0;
    }
    if level == IPPROTO_IPV6 {
        if optval.is_null() || optlen < 4 {
            return -EINVAL;
        }
        let val = *translated_ref(token, optval as *const i32);
        let enable = val != 0;
        let mut sock_inner = socket.inner.lock();
        if optname == IPV6_RECVPKTINFO {
            sock_inner.ipv6_opts.recv_pktinfo = enable;
        } else if optname == IPV6_RECVHOPLIMIT {
            sock_inner.ipv6_opts.recv_hoplimit = enable;
        } else if optname == IPV6_RECVRTHDR {
            sock_inner.ipv6_opts.recv_rthdr = enable;
        } else if optname == IPV6_RECVHOPOPTS {
            sock_inner.ipv6_opts.recv_hopopts = enable;
        } else if optname == IPV6_RECVDSTOPTS {
            sock_inner.ipv6_opts.recv_dstopts = enable;
        } else if optname == IPV6_RECVTCLASS {
            sock_inner.ipv6_opts.recv_tclass = enable;
        } else if optname == IPV6_2292PKTINFO {
            sock_inner.ipv6_opts.recv_2292pktinfo = enable;
        } else if optname == IPV6_2292HOPLIMIT {
            sock_inner.ipv6_opts.recv_2292hoplimit = enable;
        } else if optname == IPV6_2292RTHDR {
            sock_inner.ipv6_opts.recv_2292rthdr = enable;
        } else if optname == IPV6_2292HOPOPTS {
            sock_inner.ipv6_opts.recv_2292hopopts = enable;
        } else if optname == IPV6_2292DSTOPTS {
            sock_inner.ipv6_opts.recv_2292dstopts = enable;
        } else if optname == IPV6_V6ONLY {
            return 0;
        } else {
            return -ENOPROTOOPT;
        }
        trace!("sys_setsockopt: Process {} set opt = {}", current_process().getpid(), val);
        return 0;
    }
    let is_join = optname == MCAST_JOIN_GROUP || optname == IP_ADD_MEMBERSHIP;
    let is_leave = optname == MCAST_LEAVE_GROUP || optname == IP_DROP_MEMBERSHIP;
    if level == IPPROTO_IP && (is_join || is_leave) {
        if optval.is_null() || optlen < 8 {
            return -EINVAL;
        }
        let mcast_addr = *translated_ref(token, optval as *const u32);
        if is_join {
            return socket.join_multicast(mcast_addr);
        } else {
            return socket.leave_multicast(mcast_addr);
        }
    }
    if level == IPPROTO_ICMPV6 && optname == ICMP6_FILTER {
        if optval.is_null() || optlen < 32 {
            return -EINVAL;
        }
        let filter_bitmap = *translated_ref(token, optval as *const [u32; 8]);
        let mut sock_inner = socket.inner.lock();
        sock_inner.icmp6_filter = filter_bitmap;
        trace!("sys_setsockopt Process {} update ICMP6_FILTER to: {:?}", current_process().getpid(), filter_bitmap);
        return 0;
    }
    0
}

/// getsockopt 系统调用
pub fn sys_getsockopt(fd: usize, level: usize, optname: usize, optval: *mut u32, optlen: *mut u32) -> isize {
    trace!("sys_getsockopt: process {} fd = {}, level = {}, optname = {}", current_process().getpid(), fd, level, optname);
    const SOL_SOCKET: usize = 1;
    const IPPROTO_IP: usize = 0;
    const IPPROTO_TCP: usize = 6;
    const IPPROTO_UDP: usize = 17;
    const IPPROTO_IPV6: usize = 41;
    const IPV6_2292PKTINFO: usize = 2;
    const IPV6_2292HOPOPTS: usize = 3;
    const IPV6_2292DSTOPTS: usize = 4;
    const IPV6_2292RTHDR: usize = 5;
    const IPV6_2292HOPLIMIT: usize = 8;
    const IPV6_RECVPKTINFO: usize = 49;
    const IPV6_RECVHOPLIMIT: usize = 51;
    const IPV6_RECVHOPOPTS: usize = 53;
    const IPV6_RECVRTHDR: usize = 56;
    const IPV6_RECVDSTOPTS: usize = 58;
    const IPV6_RECVTCLASS: usize = 66;
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() {
        return -EBADF;
    }
    if inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    let sock = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    // 校验 level
    if level != SOL_SOCKET && level != IPPROTO_IP && level != IPPROTO_TCP
        && level != IPPROTO_UDP && level != IPPROTO_IPV6 {
        return -EOPNOTSUPP;
    }
    // 校验 optval / optlen 非空
    if optval.is_null() || optlen.is_null() {
        return -EFAULT;
    }
    // 校验 optlen 可读并检查值
    let optlen_check = inner.memory_set.translated_byte_buffer(optlen as *const u8, 4, 0);
    if optlen_check.iter().map(|s| s.len()).sum::<usize>() < 4 {
        return -EINVAL;
    }
    let mut bytes = [0u8; 4];
    let mut off = 0;
    for s in &optlen_check {
        let n = core::cmp::min(s.len(), 4 - off);
        bytes[off..off + n].copy_from_slice(&s[..n]);
        off += n;
        if off >= 4 { break; }
    }
    let olen = u32::from_ne_bytes(bytes) as usize;
    if olen < core::mem::size_of::<i32>() {
        return -EINVAL;
    }
    let user_optlen = u32::from_ne_bytes(bytes) as usize;
    // 校验 optval 可写
    let optval_check = inner.memory_set.translated_byte_buffer(optval as *const u8, user_optlen, 1);
    if optval_check.iter().map(|s| s.len()).sum::<usize>() < user_optlen {
        return -EFAULT;
    }
    // 校验 optname（IPPROTO_IP 和 IPPROTO_TCP）
    if level == IPPROTO_UDP {
        return -EOPNOTSUPP;
    }
    if level == IPPROTO_IPV6 {
        let sock_inner = sock.inner.lock();
        let enable = if optname == IPV6_RECVPKTINFO {
            sock_inner.ipv6_opts.recv_pktinfo
        } else if optname == IPV6_RECVHOPLIMIT {
            sock_inner.ipv6_opts.recv_hoplimit
        } else if optname == IPV6_RECVRTHDR {
            sock_inner.ipv6_opts.recv_rthdr
        } else if optname == IPV6_RECVHOPOPTS {
            sock_inner.ipv6_opts.recv_hopopts
        } else if optname == IPV6_RECVDSTOPTS {
            sock_inner.ipv6_opts.recv_dstopts
        } else if optname == IPV6_RECVTCLASS {
            sock_inner.ipv6_opts.recv_tclass
        } else if optname == IPV6_2292PKTINFO {
            sock_inner.ipv6_opts.recv_2292pktinfo
        } else if optname == IPV6_2292HOPLIMIT {
            sock_inner.ipv6_opts.recv_2292hoplimit
        } else if optname == IPV6_2292RTHDR {
            sock_inner.ipv6_opts.recv_2292rthdr
        } else if optname == IPV6_2292HOPOPTS {
            sock_inner.ipv6_opts.recv_2292hopopts
        } else if optname == IPV6_2292DSTOPTS {
            sock_inner.ipv6_opts.recv_2292dstopts
        } else {
            return -ENOPROTOOPT;
        };
        drop(sock_inner);
        let val: i32 = if enable { 1 } else { 0 };
        *translated_refmut(token, optval) = val as u32;
        *translated_refmut(token, optlen) = core::mem::size_of::<i32>() as u32;
        return 0;
    }
    if level == IPPROTO_IP {
        const IP_TOS: usize = 1;
        const IP_TTL: usize = 2;
        const IP_PKTINFO: usize = 8;
        const IP_MULTICAST_TTL: usize = 33;
        const IP_MULTICAST_LOOP: usize = 34;
        if optname != IP_TOS && optname != IP_TTL && optname != IP_PKTINFO
            && optname != IP_MULTICAST_TTL && optname != IP_MULTICAST_LOOP {
            return -ENOPROTOOPT;
        }
    }
    if level == IPPROTO_TCP {
        const TCP_NODELAY: usize = 1;
        const TCP_MAXSEG: usize = 2;
        const TCP_KEEPIDLE: usize = 4;
        const TCP_KEEPINTVL: usize = 5;
        const TCP_KEEPCNT: usize = 6;
        if optname != TCP_NODELAY && optname != TCP_MAXSEG && optname != TCP_KEEPIDLE
            && optname != TCP_KEEPINTVL && optname != TCP_KEEPCNT {
            return -ENOPROTOOPT;
        }
    }
    match sock.getsockopt(level, optname) {
        Ok(val) => {
            *translated_refmut(token, optval) = val as u32;
            *translated_refmut(token, optlen) = core::mem::size_of::<i32>() as u32;
            0
        }
        Err(errno) => errno,
    }
}

/// sendto 系统调用：向 socket 发送数据
pub fn sys_sendto(fd: usize, buf: *const u8, len: usize, _flags: i32, dest_addr: *const SockAddrIn, _addrlen: u32) -> isize {
    trace!("sys_sendto: process {} fd = {}, len = {}, flags = {}", current_process().getpid(), fd, len, _flags);
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if len > 65507 {
        return -EMSGSIZE;
    }
    let mut kernel_buf = vec![0u8; len];
    let user_bufs = inner.memory_set.translated_byte_buffer(buf, len, 0);
    let mut copied = 0;
    for slice in &user_bufs {
        let copy_len = core::cmp::min(slice.len(), len - copied);
        kernel_buf[copied..copied + copy_len].copy_from_slice(&slice[..copy_len]);
        copied += copy_len;
        if copied >= len {
            break;
        }
    }
    if copied < len {
        return -EFAULT;
    }
    // 当前 Socket 是否应该丢弃该 ICMPv6 报文校验
    {
        let sock_inner = socket.inner.lock();
        if sock_inner.domain == 10 && sock_inner.protocol == 58 {
            if let Some(peer_weak) = &sock_inner.peer {
                if let Some(peer_arc) = peer_weak.upgrade() {
                    if !user_bufs[0].is_empty() {
                        let peer_inner = peer_arc.lock();
                        let icmp_type = user_bufs[0][0];
                        if icmp6_filter_block(&peer_inner, icmp_type) {
                            trace!("[NET] Drop ICMPv6 packet type {} by filter", icmp_type);
                            return -EFAULT;
                        }
                    }
                }
            }
        }
    }
    // IPV6_CHECKSUM 校验：校验和字段必须完整落在数据包内
    {
        let sock_inner = socket.inner.lock();
        if let Some(offset) = sock_inner.ipv6_checksum_offset {
            if offset + 2 > len {
                return -EINVAL;
            }
        }
    }
    let tcp_conn_id = socket.inner.lock().tcp_conn_id;
    #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
    if let Some(conn_id) = tcp_conn_id {
        drop(inner);
        let mut sent = 0usize;
        while sent < kernel_buf.len() {
            match crate::net::tcp_queue_send(conn_id, &kernel_buf[sent..]) {
                Ok(0) => crate::task::suspend_current_and_run_next(),
                Ok(n) => sent += n,
                Err(()) => break,
            }
        }
        return if sent == 0 && !kernel_buf.is_empty() {
            -EPIPE
        } else {
            sent as isize
        };
    }
    let _ = tcp_conn_id;
    let sock_inner = socket.inner.lock();
    // 情况 A: 客户端在先前调用过 sys_connect，套接字里已经绑定了唯一的对端 peer
    if let Some(peer_arc) = sock_inner.peer.as_ref().and_then(|peer| peer.upgrade()) {
        let local_port = sock_inner.local_port;
        drop(sock_inner);
        let mut peer = peer_arc.lock();
        peer.rx_buffer.extend(kernel_buf.iter().copied()); // 丢进对端缓冲区
        peer.last_src_port = local_port;       // 留下自己的大名（端口）
        let waiters = peer.take_read_ready_waiters();
        drop(peer);
        for task in waiters {
            wakeup_task(task);
        }
        return len as isize;
    }
    // 情况 B: 没有绑定 peer，通过 dest_addr 投递数据
    if !dest_addr.is_null() {
        let sock_type = sock_inner.sock_type;
        let protocol = sock_inner.protocol;
        let local_port = sock_inner.local_port;
        drop(sock_inner);
        if sock_type == SOCK_RAW {
            // Raw socket: 投递给同协议的其他 raw socket
            deliver_to_raw_sockets(protocol, &kernel_buf, local_port, &socket.inner);
        } else if sock_type == SOCK_DGRAM {
            // DGRAM: 按端口查找目标 socket 并投递
            let dest: &SockAddrIn = translated_ref(token, dest_addr as *const SockAddrIn);
            try_deliver_to_dgram(dest.sin_port, sock_type, &kernel_buf, local_port);
        }
        return len as isize;
    }
    len as isize
}

/// recvfrom 系统调用：接收数据，并把发送方的地址回填给用户态
pub fn sys_recvfrom(fd: usize, buf: *mut u8, len: usize, flags: i32, src_addr: *mut SockAddrIn, addrlen_ptr: *mut u32) -> isize {
    trace!("sys_recvfrom: process {} fd = {}, len = {}, flags = {} src {} addrlen {}", current_process().getpid(), fd, len, flags, src_addr as usize, addrlen_ptr as usize);
    let token = current_user_token();
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    let socket: &Socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    // 阻塞循环：如果没数据，就挂起让出 CPU，直到有数据为止
    let tcp_conn_id = socket.inner.lock().tcp_conn_id;
    loop {
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        if tcp_conn_id.is_some() {
            crate::net::poll();
        }
        let _ = tcp_conn_id;
        let mut sock_inner = socket.inner.lock();
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        if !sock_inner.rx_buffer.is_empty() {
            // 1. 将内核缓冲区的数据搬运给用户态
            let mut user_buf = UserBuffer::new(inner.memory_set.translated_byte_buffer(buf, len, 1));
            let mut read_len = 0;
            for slice in user_buf.buffers.iter_mut() {
                let mut slice_idx = 0;
                while slice_idx < slice.len() {
                    if let Some(byte) = sock_inner.rx_buffer.pop_front() {
                        slice[slice_idx] = byte;
                        slice_idx += 1;
                        read_len += 1;
                    } else {
                        break;
                    }
                }
                if sock_inner.rx_buffer.is_empty() {
                    break;
                }
            }
            // 2. 将发送方的 IP 和端口回填给用户程序
            if !src_addr.is_null() {
                if inner.memory_set.translated_byte_buffer(src_addr as *const u8, 1, 1).is_empty() {
                    return -EFAULT;
                }
                let saddr = translated_refmut(token, src_addr);
                saddr.sin_family = sock_inner.domain as u16; // AF_INET
                saddr.sin_port = if sock_inner.tcp_conn_id.is_some() {
                    sock_inner.remote_port
                } else {
                    sock_inner.last_src_port
                };
                saddr.sin_addr = if sock_inner.tcp_conn_id.is_some() {
                    sock_inner.remote_ip
                } else {
                    [127, 0, 0, 1]
                };
                saddr.sin_zero = [0; 8];
                if !addrlen_ptr.is_null() {
                    if inner.memory_set.translated_byte_buffer(addrlen_ptr as *const u8, 1, 1).is_empty() {
                        return -EFAULT;
                    }
                    *translated_refmut(token, addrlen_ptr) = core::mem::size_of::<SockAddrIn>() as u32;
                }
            }
            return read_len as isize;
        }
        // 对端已断开且无数据：避免死循环
        if sock_inner.peer_closed || sock_inner.state == SocketState::Disconnected {
            let sock_type = sock_inner.sock_type;
            drop(sock_inner);
            // TCP 返回 0 表示 EOF
            if sock_type == 1 {
                return 0;
            }
            return -ENOTCONN;
        }
        if sock_inner.is_block == false {
            return -EAGAIN;
        }
        // 缓冲区为空，记录 waker 后真正阻塞
        let task = current_task().unwrap();
        sock_inner.register_read_waiter(&task);
        task.inner_exclusive_access().task_status = TaskStatus::Blocking;
        drop(sock_inner);
        drop(inner);
        block_current_and_run_next_if_blocking();
        if task.has_pending_signals() {
            return -EINTR;
        }
    }
}

/// sendmsg
pub fn sys_sendmsg(fd: usize, msg_ptr: *const MsgHdr, _flags: i32) -> isize {
    trace!("sys_sendmsg: process {} fd = {} msg_ptr = {} flags = {}", current_process().getpid(), fd, msg_ptr as usize, _flags);
    if msg_ptr.is_null() {
        return -EFAULT;
    }
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    if inner.memory_set.translated_byte_buffer(msg_ptr as *const u8, core::mem::size_of::<MsgHdr>(), 0).is_empty() {
        return -EFAULT;
    }
    let msg = translated_ref(token, msg_ptr);
    if msg.msg_iov.is_null() || msg.msg_iovlen == 0 {
        return -EINVAL;
    }
    if inner.memory_set.translated_byte_buffer(msg.msg_iov as *const u8, msg.msg_iovlen * core::mem::size_of::<IoVec>(), 0).is_empty() {
        return -EFAULT;
    }
    let mut tx_buffer = Vec::new();
    for i in 0..msg.msg_iovlen {
        let iov_ptr = unsafe { msg.msg_iov.add(i) };
        let iov = translated_ref(token, iov_ptr);
        if iov.len > 0 && !iov.base.is_null() {
            let buffers = inner.memory_set.translated_byte_buffer(iov.base, iov.len, 0);
            for slice in buffers {
                tx_buffer.extend_from_slice(slice);
            }
        }
    }
    if !msg.msg_name.is_null() && msg.msg_namelen == 28 {
        if inner.memory_set.translated_byte_buffer(msg.msg_name, core::mem::size_of::<SockAddrIn6>(), 0).is_empty() {
            return -EFAULT;
        }
        let saddr = translated_ref(token, msg.msg_name as *const SockAddrIn6);
        trace!("sys_sendmsg: Target IPv6: {:?}", saddr.sin6_addr);
    }
    let send_len = tx_buffer.len();
    let protocal = socket.protocol();
    let local_port = socket.local_port();
    deliver_to_raw_sockets(protocal, &tx_buffer, local_port, &socket.inner);
    trace!("sys_sendmsg: Successfully sent {} bytes", send_len);
    send_len as isize
}

/// recvmsg
pub fn sys_recvmsg(fd: usize, msg_ptr: *mut MsgHdr, _flags: i32) -> isize {
    trace!("sys_recvmsg: process {} fd = {} msg_ptr = {}, flags = {}", current_process().getpid(), fd, msg_ptr as usize, _flags);
    if msg_ptr.is_null() {
        return -EFAULT;
    }
    let token = current_user_token();
    let process = current_process();
    // 仅在 fd 查表期间持有 inner，拿到 file 后立即 drop
    let file = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        inner.fd_table[fd].clone().unwrap()
    }; // inner dropped here
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    loop {
        let mut sock_inner = socket.inner.lock();
        if !sock_inner.rx_buffer.is_empty() {
            // 临时获取 inner 用于 memory_set 翻译
            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(msg_ptr as *const u8, core::mem::size_of::<MsgHdr>(), 1).is_empty() {
                return -EFAULT;
            }
            let msg = translated_refmut(token, msg_ptr);
            if msg.msg_iov.is_null() || msg.msg_iovlen == 0 {
                return -EINVAL;
            }
            let mut read_len = 0;
            'outer: for i in 0..msg.msg_iovlen {
                let iov_ptr = unsafe { msg.msg_iov.add(i) };
                if inner.memory_set.translated_byte_buffer(iov_ptr as *const u8, core::mem::size_of::<IoVec>(), 0).is_empty() {
                    return -EFAULT;
                }
                let iov = translated_ref(token, iov_ptr);
                if iov.len > 0 && !iov.base.is_null() {
                    let mut user_buf = UserBuffer::new(inner.memory_set.translated_byte_buffer(iov.base, iov.len, 1));
                    for slice in user_buf.buffers.iter_mut() {
                        let mut slice_idx = 0;
                        while slice_idx < slice.len() {
                            if let Some(byte) = sock_inner.rx_buffer.pop_front() {
                                slice[slice_idx] = byte;
                                slice_idx += 1;
                                read_len += 1;
                            } else {
                                break 'outer;
                            }
                        }
                    }
                }
            }
            if !msg.msg_name.is_null() && msg.msg_namelen >= 28 {
                if inner.memory_set.translated_byte_buffer(msg.msg_name, 28, 1).is_empty() {
                    return -EFAULT;
                }
                let saddr6 = translated_refmut(token, msg.msg_name as *mut SockAddrIn6);
                saddr6.sin6_family = 10; // AF_INET6
                saddr6.sin6_port = sock_inner.last_src_port;
                saddr6.sin6_flowinfo = 0;
                saddr6.sin6_addr = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
                saddr6.sin6_scope_id = 0;
                msg.msg_namelen = 28;
            }
            if !sock_inner.rx_buffer.is_empty() {
                msg.msg_flags |= 0x20; // MSG_TRUNC
            } else {
                msg.msg_flags &= !0x20;
            }
            if msg.msg_controllen > 0
                && inner.memory_set.translated_byte_buffer(msg.msg_control as *const u8, msg.msg_controllen, 1).is_empty()
            {
                return -EFAULT;
            }
            let opts = &sock_inner.ipv6_opts;
            let mut control_offset = 0;
            let mut write_cmsg = |level: i32, cmsg_type: i32, data_len: usize| {
                if control_offset + 16 + data_len <= msg.msg_controllen {
                    let current_ptr = unsafe { msg.msg_control.add(control_offset) };
                    let cmsg = CmsgHdr {
                        cmsg_len: 16 + data_len,
                        cmsg_level: level,
                        cmsg_type: cmsg_type,
                    };
                    *translated_refmut(token, current_ptr as *mut CmsgHdr) = cmsg;
                    let data_ptr = unsafe { current_ptr.add(16) };
                    let zero_data = vec![0u8; data_len];
                    for i in 0..data_len {
                        unsafe {
                            *translated_refmut(token, data_ptr.add(i) as *mut u8) = zero_data[i];
                        }
                    }
                    control_offset += 16 + data_len;
                }
            };
            if opts.recv_pktinfo || opts.recv_2292pktinfo {
                let type_val = if opts.recv_pktinfo { 50 } else { 2 };
                write_cmsg(41, type_val, 20);
            }
            if opts.recv_hoplimit || opts.recv_2292hoplimit {
                let type_val = if opts.recv_hoplimit { 52 } else { 8 };
                write_cmsg(41, type_val, 4);
            }
            if opts.recv_tclass {
                write_cmsg(41, 67, 4);
            }
            msg.msg_controllen = control_offset;
            if inner.memory_set.translated_byte_buffer(msg_ptr as *const u8, core::mem::size_of::<MsgHdr>(), 1).is_empty() {
                return -EFAULT;
            }
            *translated_refmut(token, msg_ptr) = msg.clone();
            trace!("sys_recvmsg: Successfully read {} bytes into iovecs", read_len);
            return read_len as isize;
        }
        if sock_inner.state == SocketState::Disconnected {
            let sock_type = sock_inner.sock_type;
            drop(sock_inner);
            if sock_type == 1 { return 0; } // TCP 返回 0
            return -ENOTCONN;
        }
        if !sock_inner.is_block {
            return -EAGAIN;
        }
        let task = current_task().unwrap();
        sock_inner.register_read_waiter(&task);
        task.inner_exclusive_access().task_status = TaskStatus::Blocking;
        drop(sock_inner);
        block_current_and_run_next_if_blocking();
        if task.has_pending_signals() {
            return -EINTR;
        }
    }
}

pub fn sys_shutdown(fd: usize, how: usize) -> isize {
    trace!("sys_shutdown: Process {} fd {} how {}", current_process().getpid(), fd, how);
    const SHUT_RD: usize = 0;
    const SHUT_WR: usize = 1;
    const SHUT_RDWR: usize = 2;
    const TCP_FLAG_ACK: u16 = 0x0010;
    const TCP_FLAG_FIN: u16 = 0x0001;
    if (how as isize) < 0 || how > 2 {
        return -EINVAL;
    }
    let process = current_process();
    let  inner = process.inner_exclusive_access();
    if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
        return -EBADF;
    }
    let file = inner.fd_table[fd].clone().unwrap();
    drop(inner);
    // 3. 转型为 Socket
    let socket = match file.as_any().downcast_ref::<Socket>() {
        Some(s) => s,
        None => return -ENOTSOCK,
    };
    let tcp_conn_id = socket.inner.lock().tcp_conn_id;
    match how {
        SHUT_RD => {
            let mut sock_inner = socket.inner.lock();
            sock_inner.state = SocketState::Disconnected;
        },
        SHUT_WR => {
            #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
            if let Some(conn_id) = tcp_conn_id {
                crate::net::tcp_close(conn_id);
            } else {
                socket.send_control_packet(TCP_FLAG_FIN | TCP_FLAG_ACK);
            }
            #[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
            socket.send_control_packet(TCP_FLAG_FIN | TCP_FLAG_ACK);
            let mut sock_inner = socket.inner.lock();
            sock_inner.state = SocketState::Disconnected;
        },
        SHUT_RDWR => {
            #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
            if let Some(conn_id) = tcp_conn_id {
                crate::net::tcp_close(conn_id);
            }
            let mut sock_inner = socket.inner.lock();
            sock_inner.state = SocketState::Disconnected;
        },
        _ => {
            unreachable!();
        }
    }
    let _ = tcp_conn_id;
    0
}
