//! 简易 loopback socket 实现
//!
//! 支持 AF_INET + SOCK_STREAM 的最小 socket 子集，
//! 用于通过 LTP accept/bind/listen/connect 测试。

use super::File;
use crate::fs::IoVec;
use crate::mm::UserBuffer;
use crate::sync::SpinLock;
use crate::task::{suspend_current_and_run_next, block_current_and_run_next_if_blocking, current_task, current_process, wakeup_task, TaskControlBlock, TaskStatus};
use alloc::format;
use crate::timer::get_time_us;
use crate::syscall::errno::*;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use alloc::sync::{Arc, Weak};
use lazy_static::*;

/// SOCK_STREAM 常量
pub const SOCK_STREAM: usize = 1;
/// SOCK_DGRAM 常量
pub const SOCK_DGRAM: usize = 2;
/// SOCK_RAW 常量
pub const SOCK_RAW: usize = 3;
/// SOCK_SEQPACKET 常量
pub const SOCK_SEQPACKET: usize = 5;

/// 这个目前只服务于 socket, 但是和 IoVec 贴近, 所以放这里了
#[repr(C)]
#[derive(Debug, Clone)]
pub struct MsgHdr {
    /// 可选指向目的地址
    pub msg_name: *const u8,
    /// 地址长度
    pub msg_namelen: u32,
    /// 64位系统下由于下方的指针对齐，编译器自动插入的 4 字节垫片
    _pad1: u32,
    /// 分散/聚集输入输出数组（iovec 数组指针）
    pub msg_iov: *const IoVec,
    /// iovec 数组的元素个数
    pub msg_iovlen: usize,
    /// 辅助数据缓冲区（控制信息）
    pub msg_control: *const u8,
    /// 辅助数据缓冲区长度
    pub msg_controllen: usize,
    /// 接收时的标志位（sendmsg 中可忽略或透传）
    pub msg_flags: i32,
    /// 末尾 4 字节垫片，使整个结构体 8 字节对齐（共 56 字节）
    _pad2: i32,
}

/// 用户空间 sockaddr_in (ipv4) 结构
#[repr(C)]
#[derive(Debug)]
pub struct SockAddrIn {
    /// 地址族 (AF_INET = 2)
    pub sin_family: u16,
    /// 端口号（网络字节序）
    pub sin_port: u16,
    /// IPv4 地址
    pub sin_addr: [u8; 4],
    /// 填充字节
    pub sin_zero: [u8; 8],
}

/// 用户空间 sockaddr_in (ipv6) 结构
#[repr(C)]
#[derive(Debug)]
pub struct SockAddrIn6 {
    /// 地址族 (AF_INET6 = 10)
    pub sin6_family: u16,
    /// 传输层端口
    pub sin6_port: u16,
    /// IPv6 流信息
    pub sin6_flowinfo: u32,
    /// IPv6 地址
    pub sin6_addr: [u8; 16],
    /// Scope ID
    pub sin6_scope_id: u32,
}

/// 加密 sockaddr_alg 结构
#[repr(C)]
#[derive(Debug)]
pub struct SockAddrAlg {
    /// 必须是 38 (AF_ALG)
    pub salg_family: u16,
    /// 比如 "hash\0" 或 "skcipher\0" 等
    pub salg_type: [u8; 14],
    ///
    pub salg_feat: u32,
    ///
    pub salg_mask: u32,
    /// 比如 "sha256\0", "md5\0" 等
    pub salg_name: [u8; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
/// recvmsg 里用到的回填
pub struct CmsgHdr {
    /// 64位系统下为 8 字节
    pub cmsg_len: usize,
    /// 4 字节
    pub cmsg_level: i32,
    /// 4 字节
    pub cmsg_type: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
/// recvmsg 里用到的回填
pub struct In6PktInfo {
    ///
    pub ipi6_addr: [u8; 16],
    ///
    pub ipi6_ifindex: u32,
}

/// socket 内部状态
#[derive(PartialEq, Clone, Copy)]
#[derive(Debug)]
pub enum SocketState {
    /// 初始创建
    Created,
    /// 已绑定地址
    Bound,
    /// 正在监听
    Listening,
    /// 已连接
    Connected,
    /// 已断开
    Disconnected,
}

#[derive(Default)]
pub struct Ipv6AncillaryOptions {
    pub recv_pktinfo: bool,
    pub recv_hoplimit: bool,
    pub recv_rthdr: bool,
    pub recv_hopopts: bool,
    pub recv_dstopts: bool,
    pub recv_tclass: bool,
    pub recv_2292pktinfo: bool,
    pub recv_2292hoplimit: bool,
    pub recv_2292rthdr: bool,
    pub recv_2292hopopts: bool,
    pub recv_2292dstopts: bool,
}

#[derive(Clone, Copy, Debug)]
#[repr(C, packed)]
pub struct TcpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq_no: u32,
    pub ack_no: u32,
    pub data_offset_reserved_flags: u16,
    pub window_size: u16,
    pub checksum: u16,
    pub urgent_pointer: u16,
}

pub struct SocketInner {
    pub state: SocketState,
    pub domain: usize,
    pub sock_type: usize,
    pub is_block: bool,
    pub protocol: usize,
    pub local_port: u16,
    pub last_src_port: u16,
    /// 因为 connect 目的而创建出来的 socket 不应该取消全局注册
    pub created_for_connect: bool,
    pub pending: VecDeque<Arc<SpinLock<SocketInner>>>,
    pub multicast_groups: Vec<u32>,
    pub rx_buffer: VecDeque<u8>,
    pub peer: Option<Weak<SpinLock<SocketInner>>>,
    pub read_waiters: Vec<Weak<TaskControlBlock>>,
    pub accept_waiters: Vec<Weak<TaskControlBlock>>,
    pub poll_waiters: Vec<Weak<TaskControlBlock>>,
    pub last_change_time: usize,
    /// IPV6_CHECKSUM 偏移量（None 表示未设置）
    pub ipv6_checksum_offset: Option<usize>,
    /// 过滤 ICMPv6 报文
    pub icmp6_filter: [u32; 8],
    /// 是否接收 IPv6 数据包辅助信息
    pub ipv6_opts: Ipv6AncillaryOptions,
    /// 若为真实网卡 TCP 连接，则记录内核网络栈中的连接 ID
    pub tcp_conn_id: Option<usize>,
    /// 真实网卡 TCP 连接对端 IPv4 地址
    pub remote_ip: [u8; 4],
    /// 真实网卡 TCP 连接对端端口（网络字节序）
    pub remote_port: u16,
    /// 对端是否已发送 FIN/RST 关闭写端
    pub peer_closed: bool,
}

impl SocketInner {
    fn register_waiter(waiters: &mut Vec<Weak<TaskControlBlock>>, task: &Arc<TaskControlBlock>) {
        waiters.retain(|waiter| waiter.strong_count() != 0);
        let task_weak = Arc::downgrade(task);
        if !waiters.iter().any(|waiter| waiter.ptr_eq(&task_weak)) {
            waiters.push(task_weak);
        }
    }

    fn take_waiters(waiters: &mut Vec<Weak<TaskControlBlock>>) -> Vec<Arc<TaskControlBlock>> {
        waiters.drain(..).filter_map(|waiter| waiter.upgrade()).collect()
    }

    pub fn register_read_waiter(&mut self, task: &Arc<TaskControlBlock>) {
        Self::register_waiter(&mut self.read_waiters, task);
    }

    pub fn register_accept_waiter(&mut self, task: &Arc<TaskControlBlock>) {
        Self::register_waiter(&mut self.accept_waiters, task);
    }

    pub fn register_poll_waiter(&mut self, task: &Arc<TaskControlBlock>) {
        Self::register_waiter(&mut self.poll_waiters, task);
    }

    pub fn unregister_poll_waiter(&mut self, task: &Arc<TaskControlBlock>) {
        let task_weak = Arc::downgrade(task);
        self.poll_waiters.retain(|waiter| waiter.strong_count() != 0 && !waiter.ptr_eq(&task_weak));
    }

    pub fn take_read_ready_waiters(&mut self) -> Vec<Arc<TaskControlBlock>> {
        let mut waiters = Self::take_waiters(&mut self.read_waiters);
        waiters.extend(Self::take_waiters(&mut self.poll_waiters));
        waiters
    }

    pub fn take_accept_ready_waiters(&mut self) -> Vec<Arc<TaskControlBlock>> {
        let mut waiters = Self::take_waiters(&mut self.accept_waiters);
        waiters.extend(Self::take_waiters(&mut self.poll_waiters));
        waiters
    }

    pub fn take_all_waiters(&mut self) -> Vec<Arc<TaskControlBlock>> {
        let mut waiters = Self::take_waiters(&mut self.read_waiters);
        waiters.extend(Self::take_waiters(&mut self.accept_waiters));
        waiters.extend(Self::take_waiters(&mut self.poll_waiters));
        waiters
    }
}

fn wake_waiters(waiters: Vec<Arc<TaskControlBlock>>) {
    for task in waiters {
        wakeup_task(task);
    }
}

/// 涉及网卡的操作，暂时不知道放哪
#[repr(C)]
pub struct Ifreq {
    /// 网卡名称
    pub ifr_name: [u8; 16], 
    /// 联合体部分
    pub ifr_ifindex: i32, 
}

/// 简易 loopback socket
pub struct Socket {
    ///
    pub inner: Arc<SpinLock<SocketInner>>,
}

lazy_static! {
    // 全局监听 socket 注册表，key = (端口号, sock_type)
    static ref SOCKET_REGISTRY: SpinLock<BTreeMap<(u16, usize), Arc<SpinLock<SocketInner>>>> =
        SpinLock::new(BTreeMap::new());

    // 全局 raw socket 注册表，用于 sendto/recvfrom 在 raw socket 间投递数据
    static ref RAW_SOCKET_REGISTRY: SpinLock<Vec<Weak<SpinLock<SocketInner>>>> =
        SpinLock::new(Vec::new());

    // raw socket 待投递缓冲区：当 sendto 时目标 raw socket 尚不存在，数据暂存于此
    // key = 协议号, value = (数据, 源端口) 队列
    static ref RAW_PENDING: SpinLock<BTreeMap<usize, VecDeque<(Vec<u8>, u16)>>> =
        SpinLock::new(BTreeMap::new());
}

impl Socket {
    /// 创建新的 socket（初始状态 Created）
    pub fn new(domain: usize, sock_type: usize, protocol: usize, is_block: bool) -> Self {
        let inner = Arc::new(
            SpinLock::new(SocketInner {
                state: SocketState::Created,
                domain,
                sock_type,
                is_block: is_block,
                protocol,
                local_port: 0,
                last_src_port: 0,
                created_for_connect: false,
                pending: VecDeque::new(),
                multicast_groups: Vec::new(),
                rx_buffer: VecDeque::new(),
                peer: None,
                read_waiters: Vec::new(),
                accept_waiters: Vec::new(),
                poll_waiters: Vec::new(),
                last_change_time: get_time_us(),
                ipv6_checksum_offset: None,
                icmp6_filter: [0; 8],
                ipv6_opts: Ipv6AncillaryOptions::default(),
                tcp_conn_id: None,
                remote_ip: [0; 4],
                remote_port: 0,
                peer_closed: false,
            })
        );
        // raw socket 创建时：注册到 raw 注册表，并消费待投递缓冲区中的遗留数据
        if sock_type == SOCK_RAW {
            RAW_SOCKET_REGISTRY.lock().push(Arc::downgrade(&inner));
            // 将之前缓存的同协议数据写入 rx_buffer
            let mut pending_map = RAW_PENDING.lock();
            if let Some(queue) = pending_map.get_mut(&protocol) {
                let mut raw_inner = inner.lock();
                while let Some((data, src_port)) = queue.pop_front() {
                    raw_inner.rx_buffer.extend(data.iter().copied());
                    raw_inner.last_src_port = src_port;
                }
            }
        }
        Self { inner }
    }

    /// 绑定地址（port 为网络字节序的端口号）
    pub fn bind(&self, port: u16) -> isize {
        let sock_type = self.sock_type();
        let mut inner = self.inner.lock();
        if inner.sock_type != SOCK_RAW && inner.state != SocketState::Created {
            return -EINVAL;
        }
        if port == 0 {
            // 要为它隐式绑定一个临时端口
            let port_loader = 49152..65535;
            let mut ephemeral_port = 0;
            let registry = SOCKET_REGISTRY.lock();
            for p in port_loader {
                if !registry.contains_key(&(p, sock_type)) {
                    ephemeral_port = p;
                    break;
                }
            }
            drop(registry);
            inner.local_port = ephemeral_port;
        }
        else {
            inner.local_port = port;
        }
        inner.state = SocketState::Bound;
        SOCKET_REGISTRY.lock().insert((inner.local_port, sock_type), self.inner.clone());
        0
    }

    /// 标记为监听状态，并注册到全局端口表
    pub fn listen(&self) -> isize {
        let port = {
            let inner = self.inner.lock();
            if inner.state != SocketState::Bound {
                return -EINVAL;
            }
            inner.local_port
        };
        // 只有tcp会监听
        SOCKET_REGISTRY.lock().insert((port, SOCK_STREAM), self.inner.clone());
        self.inner.lock().state = SocketState::Listening;
        0
    }

    /// 尝试接受连接
    pub fn accept(&self) -> Result<Socket, isize> {
        let mut inner = self.inner.lock();
        if inner.sock_type == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        if inner.state != SocketState::Listening {
            return Err(-EINVAL);
        }
        inner.pending.pop_front()
            .map(|peer_inner| Socket { inner: peer_inner })
            .ok_or(-EAGAIN)
    }

    /// pselect6 判断是否可以读
    pub fn have_sth_to_read(&self) -> bool {
        let inner = self.inner.lock();
        match inner.sock_type {
            SOCK_STREAM => {
                !inner.rx_buffer.is_empty()
                    || !inner.pending.is_empty()
                    || inner.peer_closed
                    || inner.state == SocketState::Disconnected
            },
            SOCK_DGRAM | SOCK_RAW => {
                !inner.rx_buffer.is_empty()
            },
            _ => {
                false
            }
        }
    }

    /// pselect6 判断是否可以写
    pub fn have_sth_to_write(&self) -> bool {
        self.inner.lock().state == SocketState::Connected
    }

    /// 获取绑定的本地端口
    pub fn local_port(&self) -> u16 {
        self.inner.lock().local_port
    }

    /// 获取 socket 类型
    pub fn sock_type(&self) -> usize {
        self.inner.lock().sock_type
    }

    /// 获取协议号
    pub fn protocol(&self) -> usize {
        self.inner.lock().protocol
    }

    /// 获取对端端口
    pub fn peer_port(&self) -> Result<u16, isize> {
        let inner = self.inner.lock();
        if let Some(peer_weak) = &inner.peer {
            if let Some(peer_arc) = peer_weak.upgrade() {
                let peer_port = peer_arc.lock().local_port;
                return Ok(peer_port);
            }
        }
        Err(-ENOTCONN)
    }

    /// 获取last_src_port
    pub fn last_src_port(&self) -> u16 {
        self.inner.lock().last_src_port
    }

    /// 获取套接字选项
    pub fn getsockopt(&self, level: usize, optname: usize) -> Result<i32, isize> {
        const SOL_SOCKET: usize = 1;
        const SO_SNDBUF: usize = 7;
        const SO_RCVBUF: usize = 8;
        const IPPROTO_IPV6: usize = 41;
        const IPV6_CHECKSUM: usize = 7;
        match (level, optname) {
            (SOL_SOCKET, SO_SNDBUF) | (SOL_SOCKET, SO_RCVBUF) => {
                Ok(262144)
            }
            (IPPROTO_IPV6, IPV6_CHECKSUM) => {
                let inner = self.inner.lock();
                Ok(inner.ipv6_checksum_offset.map(|v| v as i32).unwrap_or(-1))
            }
            _ => {
                Err(-92)
            }
        }
    }

    /// 尝试接受连接
    /// 成功返回 Ok(Socket)，失败返回 Err(负 errno)
    /// 加入组播组，返回 0 成功，负值失败
    pub fn join_multicast(&self, mcast_addr: u32) -> isize {
        let mut inner = self.inner.lock();
        if inner.multicast_groups.contains(&mcast_addr) {
            return 0;
        }
        inner.multicast_groups.push(mcast_addr);
        0
    }

    /// 离开组播组，若未加入则返回 -EADDRNOTAVAIL
    pub fn leave_multicast(&self, mcast_addr: u32) -> isize {
        let mut inner = self.inner.lock();
        if let Some(pos) = inner.multicast_groups.iter().position(|&g| g == mcast_addr) {
            inner.multicast_groups.remove(pos);
            0
        } else {
            -EADDRNOTAVAIL
        }
    }
    /// fin包
    pub fn send_control_packet(&self, flags: u16) {
        let mut header = TcpHeader {
            src_port: self.local_port().to_be(),
            dst_port: {
                match self.peer_port() {
                    Ok(port) => port.to_be(),
                    Err(_) => 0u16.to_be(),
                }
            },
            seq_no: 0,
            ack_no: 0,
            data_offset_reserved_flags: 0, 
            window_size: 0u16.to_be(),
            checksum: 0,
            urgent_pointer: 0,
        };
        let data_offset = 5u16 << 12;
        header.data_offset_reserved_flags = (data_offset | flags).to_be();
        header.checksum = self.calculate_tcp_checksum(&header, &[]);
        let slice = unsafe {
            core::slice::from_raw_parts(
                &header as *const TcpHeader as *const u8,
                core::mem::size_of::<TcpHeader>(),
            )
        };
        let inner = self.inner.lock();
        if let Some(peer_weak) = &inner.peer {
            if let Some(peer_arc) = peer_weak.upgrade() {
                let mut peer = peer_arc.lock();
                peer.rx_buffer.extend(slice.iter().copied());
                peer.last_src_port = inner.local_port;
            }
        }
    }
    fn calculate_tcp_checksum(&self, header: &TcpHeader, data: &[u8]) -> u16 {
        let mut sum = 0u32;
        // 包含：源 IP (4字节), 目的 IP (4字节), 保留 (1字节=0), 协议号 (1字节=6), TCP总长度 (2字节)
        let src_bytes = 0u32.to_be_bytes();
        let dst_bytes = 0u32.to_be_bytes();
        for chunk in src_bytes.chunks(2) {
            sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
        }
        for chunk in dst_bytes.chunks(2) {
            sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
        }
        sum += 6u32;
        sum += (core::mem::size_of::<TcpHeader>() + data.len()) as u32;
        let header_bytes = unsafe {
            core::slice::from_raw_parts(
                header as *const TcpHeader as *const u16,
                core::mem::size_of::<TcpHeader>() / 2
            )
        };
        for &word in header_bytes {
            sum += u16::from_be(word) as u32;
        }
        while sum >> 16 != 0 {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }
}

impl File for Socket {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let tcp_conn_id = self.inner.lock().tcp_conn_id;
        loop {
            #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
            if tcp_conn_id.is_some() {
                crate::net::poll();
            }
            let mut inner = self.inner.lock();
            if !inner.rx_buffer.is_empty() {
                // 缓冲区有数据：正常排队读出，返回读到的字节数
                let mut read_len = 0;
                for slice in buf.buffers.iter_mut() {
                    let mut slice_idx = 0;
                    while slice_idx < slice.len() {
                        if let Some(byte) = inner.rx_buffer.pop_front() {
                            slice[slice_idx] = byte;
                            slice_idx += 1;
                            read_len += 1;
                        } else {
                            break;
                        }
                    }
                    if inner.rx_buffer.is_empty() {
                        break;
                    }
                }
                return read_len;
            } else {
                // TCP 连接断开且缓冲已排空时返回 0 触发标准 EOF；
                // DGRAM/RAW 则永远阻塞等待数据（它们没有"连接"概念）
                if inner.sock_type == 1
                    && (inner.peer_closed || inner.state != SocketState::Connected)
                {
                    return 0;
                }
                // 暂时没数据：释放锁，主动挂起，等待下一次调度后再试
                if inner.is_block == false {
                    return -EAGAIN as isize as usize;
                }
                // 记录等待读取的任务，以便对端 write 或定时器轮询网卡时唤醒
                let block_pid = current_process().getpid();
                let block_tid = current_task().unwrap().tid;
                debug!("[sock-read-block] pid={} tid={} port={}", block_pid, block_tid, inner.local_port);
                let task = current_task().unwrap();
                inner.register_read_waiter(&task);
                task.inner_exclusive_access().task_status = TaskStatus::Blocking;
                drop(inner);
                let _ = tcp_conn_id;
                block_current_and_run_next_if_blocking();
            }
        }
    }
    fn write(&self, buf: UserBuffer) -> usize {
        let (state, domain, protocol, tcp_conn_id) = {
            let inner = self.inner.lock();
            (inner.state, inner.domain, inner.protocol, inner.tcp_conn_id)
        };
        if state != SocketState::Connected {
            //error!("[SOCK-WRITE] pid={} state={:?} NOT-CONNECTED -> 0", current_process().getpid(), state);
            return 0;
        }
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        if let Some(conn_id) = tcp_conn_id {
            let mut raw = Vec::with_capacity(buf.len());
            for slice in buf.buffers.iter() {
                raw.extend_from_slice(slice);
            }
            let mut sent = 0usize;
            while sent < raw.len() {
                match crate::net::tcp_queue_send(conn_id, &raw[sent..]) {
                    Ok(0) => suspend_current_and_run_next(),
                    Ok(n) => sent += n,
                    Err(()) => break,
                }
            }
            return sent;
        }
        let _ = tcp_conn_id;
        let mut total_len = 0;
        for slice in buf.buffers.iter() {
            total_len += slice.len();
        }
        if domain == 10 && protocol == 58 {
            if !buf.buffers.is_empty() {
                let icmp_type = buf.buffers[0][0]; 
                let inner = self.inner.lock();
                if icmp6_filter_block(&inner, icmp_type) {
                    trace!("[NET] Drop ICMPv6 packet type {} by filter", icmp_type);
                    return 0;
                }
            }
        }
        // 写入数据意味着：把自己的数据推入对端的 rx_buffer
        loop {
            let inner = self.inner.lock();
            if let Some(peer_weak) = &inner.peer {
                if let Some(peer_arc) = peer_weak.upgrade() {
                    let mut peer = peer_arc.lock();
                    // 如果多次写太多写爆了, 就阻塞一会儿
                    if 1024 * 1024 - peer.rx_buffer.len() < total_len {
                        drop(peer);
                        drop(inner);
                        suspend_current_and_run_next();
                        continue;
                    }
                    let mut write_len = 0;
                    for slice in buf.buffers.iter() {
                        peer.rx_buffer.extend(slice.iter().copied());
                        write_len += slice.len();
                    }
                    peer.last_src_port = inner.local_port;
                    peer.last_change_time = get_time_us();
                    let waiters = peer.take_read_ready_waiters();
                    drop(peer);
                    drop(inner);
                    wake_waiters(waiters);
                    return write_len;
                }
            }
            return 0; // 对端已经不存在了
        }
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // 仅当没有其他 Socket 引用此 SocketInner 时才真正清理。
        // fork 后子进程关闭继承的 fd 时 strong_count >= 3（父Socket + 子Socket + 注册表），
        // 此时不能修改状态/通知对端/移除注册表，否则会破坏父进程的 socket。
        if Arc::strong_count(&self.inner) > 2 {
            return;
        }
        let mut inner = self.inner.lock();
        let sock_type = inner.sock_type;
        let tcp_conn_id = inner.tcp_conn_id.take();
        let mut waiters = Vec::new();
        inner.state = SocketState::Disconnected;
        if let Some(peer_weak) = &inner.peer {
            if let Some(peer_arc) = peer_weak.upgrade() {
                if Arc::ptr_eq(&peer_arc, &self.inner) {
                    inner.state = SocketState::Disconnected;
                }
                else {
                    let mut peer = peer_arc.lock();
                    peer.state = SocketState::Disconnected;
                    waiters = peer.take_all_waiters();
                }
            }
        }
        // 清理端口注册表
        if sock_type != SOCK_RAW && !inner.created_for_connect {
            let mut registry = SOCKET_REGISTRY.lock();
            registry.remove(&(inner.local_port, sock_type));
        } else {
            // 清理 raw socket 注册表中的死条目
            let mut raw_registry = RAW_SOCKET_REGISTRY.lock();
            raw_registry.retain(|weak| weak.upgrade().is_some());
        }
        drop(inner);
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        if let Some(conn_id) = tcp_conn_id {
            crate::net::tcp_close(conn_id);
        }
        let _ = tcp_conn_id;
        wake_waiters(waiters);
    }
}

/// 向匹配协议的 raw socket 投递数据（用于 sendto 情况 B）
/// 返回 true 表示至少投递到了一个目标，false 表示没有目标（数据被缓存）
pub fn deliver_to_raw_sockets(protocol: usize, data: &[u8], src_port: u16, exclude: &Arc<SpinLock<SocketInner>>) {
    let mut registry = RAW_SOCKET_REGISTRY.lock();
    // 先清理死引用
    registry.retain(|weak| weak.upgrade().is_some());
    let mut delivered = false;
    let mut waiters = Vec::new();
    for weak in registry.iter() {
        if let Some(inner) = weak.upgrade() {
            if Arc::ptr_eq(&inner, exclude) {
                continue;
            }
            let mut target = inner.lock();
            if target.protocol == protocol {
                if target.domain == 10 && target.protocol == 58 {
                    let icmp_type = data[0];
                    if icmp6_filter_block(&target, icmp_type) {
                        trace!("[NET] Drop ICMPv6 packet type {} by filter", icmp_type);
                        return;
                    }
                }
                target.rx_buffer.extend(data.iter().copied());
                target.last_src_port = src_port;
                waiters.extend(target.take_read_ready_waiters());
                delivered = true;
            }
        }
    }
    // 没有在线接收者时，缓存数据等待目标创建
    if !delivered {
        let mut pending_map = RAW_PENDING.lock();
        pending_map
            .entry(protocol)
            .or_insert_with(VecDeque::new)
            .push_back((data.to_vec(), src_port));
    }
    drop(registry);
    wake_waiters(waiters);
}

/// 按端口向 DGRAM socket 投递数据（用于 sendto 情况 B）
pub fn try_deliver_to_dgram(port: u16, sock_type: usize, data: &[u8], src_port: u16) {
    let registry = SOCKET_REGISTRY.lock();
    let mut waiters = Vec::new();
    if let Some(target) = registry.get(&(port, sock_type)) {
        let mut target_inner = target.lock();
        if target_inner.domain == 10 && target_inner.protocol == 58 {
            let icmp_type = data[0];
            if icmp6_filter_block(&target_inner, icmp_type) {
                trace!("[NET] Drop ICMPv6 packet type {} by filter", icmp_type);
                return;
            }
        }
        target_inner.rx_buffer.extend(data.iter().copied());
        target_inner.last_src_port = src_port;
        waiters = target_inner.take_read_ready_waiters();
    }
    drop(registry);
    wake_waiters(waiters);
}

/// 检查当前 Socket 是否应该丢弃该 ICMPv6 报文
pub fn icmp6_filter_block(sock_inner: &SocketInner, icmp_type: u8) -> bool {
    let word_idx = (icmp_type >> 5) as usize;
    let bit_idx = (icmp_type & 31) as usize;
    (sock_inner.icmp6_filter[word_idx] & (1 << bit_idx)) != 0
}

/// 连接到一个监听中的 socket（按端口查找）
pub fn socket_connect(client: &Socket, port: u16) -> isize {
    let local_port = client.local_port();
    let sock_type = client.inner.lock().sock_type;
    if local_port == 0 {
        // 要为它隐式绑定一个临时端口
        let port_loader = 49152..65535;
        let mut ephemeral_port = 0;
        let registry = SOCKET_REGISTRY.lock();
        for p in port_loader {
            if !registry.contains_key(&(p, sock_type)) {
                ephemeral_port = p;
                break;
            }
        }
        drop(registry);
        client.inner.lock().local_port = ephemeral_port;
        SOCKET_REGISTRY.lock().insert((ephemeral_port, sock_type), client.inner.clone());
    }
    let server_inner = SOCKET_REGISTRY.lock().get(&(port, sock_type)).cloned();
    if let Some(server_inner) = server_inner {
        if sock_type == 1 {
            let mut server = server_inner.lock();
            if server.state != SocketState::Listening {
                return -ECONNREFUSED;
            }
            // 为服务端独立创建一个连接成功的 SocketInner
            let server_connected_inner = Arc::new(
                SpinLock::new(SocketInner {
                    state: SocketState::Connected,
                    domain: server.domain,
                    sock_type: server.sock_type,
                    is_block: server.is_block,
                    protocol: server.protocol,
                    local_port: port,
                    last_src_port: port,
                    created_for_connect: true,
                    pending: VecDeque::new(),
                    multicast_groups: Vec::new(),
                    rx_buffer: VecDeque::new(),
                    peer: Some(Arc::downgrade(&client.inner)),
                    read_waiters: Vec::new(),
                    accept_waiters: Vec::new(),
                    poll_waiters: Vec::new(),
                    last_change_time: get_time_us(),
                    ipv6_checksum_offset: None,
                    icmp6_filter: [0; 8],
                    ipv6_opts: Ipv6AncillaryOptions::default(),
                    tcp_conn_id: None,
                    remote_ip: [0; 4],
                    remote_port: 0,
                    peer_closed: false,
                })
            );

            // 配置客户端的状态与对端指针
            let mut client_inner = client.inner.lock();
            client_inner.state = SocketState::Connected;
            client_inner.peer = Some(Arc::downgrade(&server_connected_inner));
            drop(client_inner);
            // 将服务端的连接半体放入监听队列中，供 accept 弹出
            server.pending.push_back(server_connected_inner);
            let waiters = server.take_accept_ready_waiters();
            drop(server);
            wake_waiters(waiters);
        }
        if sock_type == 2 {
            let mut client_inner = client.inner.lock();
            client_inner.state = SocketState::Connected;
            client_inner.peer = Some(Arc::downgrade(&server_inner));
            drop(client_inner);
        }
        0
    } else {
        // 只是探路
        if sock_type == 2 {
            return 0;
        }
        -ECONNREFUSED
    }
}

/// 人肉判断是不是支持的加密算法
pub fn is_valid_salg_name(salg_name: &str) -> bool {
    let salg_name = if let Some(pos) = salg_name.find('\0') {
        &salg_name[..pos]
    } else {
        salg_name
    };
    let valid_algs: Vec<&str> = [
        "authenc(hmac(sha256),cbc(aes))",
        "cbc(aes)",
        "hmac(sha3-512)",
        "hmac(sha3-512-generic)",
        "hmac(sha3-256)",
        "hmac(sha3-256-generic)",
        "hmac(sha224)",
        "hmac(sha224-generic)",
        "hmac(sha1)",
        "hmac(sha1-generic)",
        "hmac(md5)",
        "hmac(md5-generic)",
        "hmac(sm3)",
        "hmac(sm3-generic)",
        "hmac(sha256)",
        "hmac(sha256-generic)",
        "hmac(sha512)",
        "hmac(sha512-generic)",
        "rfc7539(chacha20,poly1305)",
        "__ecb(aes)",
        "__cbc(aes)",
        "__cts(cbc(aes))",
        "__ctr(aes)",
        "__xts(aes)",
        "__rfc4106(gcm(aes))",
        "__gcm(aes)",
        "__xctr(aes)",
        "xctr(aes)",
        "__xctr(aes)",
        "gcm(aes)",
        "rfc4106(gcm(aes))",
        "__gcm(aes)",
        "__rfc4106(gcm(aes))",
        "xts(aes)",
        "ctr(aes)",
        "cts(cbc(aes))",
        "cbc(aes)",
        "ecb(aes)",
        "__xts(aes)",
        "__ctr(aes)",
        "__cts(cbc(aes))",
        "__cbc(aes)",
        "__ecb(aes)",
        "aes",
        "jitterentropy_rng",
        "crc64-rocksoft",
        "ghash",
        "stdrng",
        "crct10dif",
        "crc32c",
        "zlib-deflate",
        "deflate",
        "deflate",
        "aes",
        "sha3-512",
        "sha3-512-generic",
        "sha3-384",
        "sha3-384-generic",
        "sha3-256",
        "sha3-256-generic",
        "sha3-224",
        "sha3-224-generic",
        "sha384",
        "sha384-generic",
        "sha512",
        "sha512-generic",
        "sha224",
        "sha224-generic",
        "sha256",
        "sha256-generic",
        "sha1",
        "sha1-generic",
        "sm3",
        "sm3-generic",
        "md5",
        "md5-generic",
        "ecb(cipher_null)",
        "digest_null",
        "compress_null",
        "cipher_null",
        "rsa",
    ].iter().cloned().collect();
    valid_algs.contains(&salg_name)
}

/// 生成 /proc/net/tcp 内容
pub fn proc_net_tcp() -> Vec<u8> {
    use alloc::string::String;
    let mut content = String::from(
        "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
    );
    let registry = SOCKET_REGISTRY.lock();
    let mut slot = 0usize;
    let mut entries: Vec<(u16, SocketState, Option<u16>)> = Vec::new();
    // 收集注册表中的 socket 信息（释放锁后再格式化）
    for ((port, sock_type), inner) in registry.iter() {
        if *sock_type != SOCK_STREAM {
            continue;
        }
        let si = inner.lock();
        let peer_port = si.peer.as_ref()
            .and_then(|w| w.upgrade())
            .map(|p| p.lock().local_port);
        entries.push((*port, si.state, peer_port));
        // 遍历监听 socket 的 accept 队列
        for pending_inner in si.pending.iter() {
            let pi = pending_inner.lock();
            let pp = pi.peer.as_ref()
                .and_then(|w| w.upgrade())
                .map(|p| p.lock().local_port);
            entries.push((pi.local_port, pi.state, pp));
        }
    }
    drop(registry);
    for (local_port, state, rem_port) in entries {
        let st = match state {
            SocketState::Listening => "0A",
            SocketState::Connected => "01",
            _ => "0A",
        };
        let local_hex = format!("{:04X}", local_port);
        let rem_hex = rem_port.map(|p| format!("{:04X}", p)).unwrap_or_else(|| "0000".into());
        content.push_str(&format!(
            "{:3}: 0100007F:{} 00000000:{} {} 00000000:00000000 00:00000000 00000000     0        0 {}\n",
            slot, local_hex, rem_hex, st, slot + 1000
        ));
        slot += 1;
    }
    content.into_bytes()
}

/// 按主机字节序端口查找正在监听的 TCP socket（供真实网卡 TCP 协议栈使用）。
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub fn lookup_tcp_listener(dst_port_host: u16) -> Option<Arc<SpinLock<SocketInner>>> {
    let registry = SOCKET_REGISTRY.lock();
    let listener = registry.get(&(dst_port_host.to_be(), SOCK_STREAM))?.clone();
    drop(registry);
    let is_listening = listener.lock().state == SocketState::Listening;
    if is_listening {
        Some(listener)
    } else {
        None
    }
}

/// 构造已建立的真实网卡 TCP 连接对应的 `SocketInner`。
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub fn new_accepted_tcp_socket_inner(
    conn_id: usize,
    local_port_be: u16,
    remote_ip: [u8; 4],
    remote_port_be: u16,
) -> Arc<SpinLock<SocketInner>> {
    Arc::new(SpinLock::new(SocketInner {
        state: SocketState::Connected,
        domain: 2,
        sock_type: SOCK_STREAM,
        is_block: true,
        protocol: 0,
        local_port: local_port_be,
        last_src_port: remote_port_be,
        created_for_connect: true,
        pending: VecDeque::new(),
        multicast_groups: Vec::new(),
        rx_buffer: VecDeque::new(),
        peer: None,
        read_waiters: Vec::new(),
        accept_waiters: Vec::new(),
        poll_waiters: Vec::new(),
        last_change_time: get_time_us(),
        ipv6_checksum_offset: None,
        icmp6_filter: [0; 8],
        ipv6_opts: Ipv6AncillaryOptions::default(),
        tcp_conn_id: Some(conn_id),
        remote_ip,
        remote_port: remote_port_be,
        peer_closed: false,
    }))
}
