//! POSIX 消息队列（mqueue）文件系统实现

use super::File;
use crate::mm::UserBuffer;
use crate::sync::SpinLock;
use crate::task::{suspend_current_and_run_next, current_process};
use crate::syscall::errno::*;
use alloc::collections::BTreeMap;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use lazy_static::*;

/// mq_attr 结构（用户态）
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MqAttr {
    /// 队列标志（O_NONBLOCK）
    pub mq_flags: i64,
    /// 最大消息数
    pub mq_maxmsg: i64,
    /// 最大消息大小
    pub mq_msgsize: i64,
    /// 当前消息数
    pub mq_curmsgs: i64,
    /// 保留字段
    pub _reserved: [i64; 4],
}

impl Default for MqAttr {
    fn default() -> Self {
        Self {
            mq_flags: 0,
            mq_maxmsg: 10,
            mq_msgsize: 8192,
            mq_curmsgs: 0,
            _reserved: [0; 4],
        }
    }
}

/// sigevent 结构（简化版）
#[allow(unused)]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Sigevent {
    /// 通知值
    pub sigev_value: usize,
    /// 信号编号
    pub sigev_signo: i32,
    /// 通知方式
    pub sigev_notify: i32,
    /// 通知函数指针
    pub sigev_notify_function: usize,
    /// 通知线程属性
    pub sigev_notify_attributes: usize,
    /// 通知线程 ID
    pub sigev_notify_thread_id: usize,
}

/// 消息队列内部数据
pub struct MqueueInner {
    /// 队列名
    pub name: String,
    /// 队列属性
    pub attr: MqAttr,
    /// 消息列表（数据, 优先级）
    pub messages: VecDeque<(Vec<u8>, u32)>,
    /// 非阻塞模式
    pub nonblock: bool,
    /// 已标记删除
    pub unlinked: bool,
}

/// POSIX 消息队列文件对象
pub struct Mqueue {
    /// 内部可共享数据
    pub inner: Arc<SpinLock<MqueueInner>>,
}

/// System V msqid_ds 结构（匹配 musl riscv64 布局，120 字节）
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MsqidDs {
    /// IPC 权限
    pub msg_perm: IpcPerm,
    /// 最后发送时间
    pub msg_stime: usize,
    /// 最后接收时间
    pub msg_rtime: usize,
    /// 最后修改时间
    pub msg_ctime: usize,
    /// 当前字节数
    pub msg_cbytes: usize,
    /// 当前消息数
    pub msg_qnum: usize,
    /// 最大字节数
    pub msg_qbytes: usize,
    /// 最后发送进程 PID
    pub msg_lspid: i32,
    /// 最后接收进程 PID
    pub msg_lrpid: i32,
    /// 保留字段
    pub __reserved: [usize; 2],
}

impl Default for MsqidDs {
    fn default() -> Self {
        Self {
            msg_perm: IpcPerm::default(),
            msg_stime: 0,
            msg_rtime: 0,
            msg_ctime: 0,
            msg_cbytes: 0,
            msg_qnum: 0,
            msg_qbytes: 16384,
            msg_lspid: 0,
            msg_lrpid: 0,
            __reserved: [0; 2],
        }
    }
}

/// IPC 权限结构（匹配 musl riscv64 布局）
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct IpcPerm {
    /// IPC key
    pub key: u32,
    /// 所有者 uid
    pub uid: u32,
    /// 所有者 gid
    pub gid: u32,
    /// 创建者 uid
    pub cuid: u32,
    /// 创建者 gid
    pub cgid: u32,
    /// 权限模式
    pub mode: u32,
    /// 序列号
    pub __seq: i32,
    /// 填充 1
    pub __pad1: i32,
    /// 填充 2
    pub __pad2: usize,
    /// 填充 3
    pub __pad3: usize,
}

impl Default for IpcPerm {
    fn default() -> Self {
        Self {
            key: 0,
            uid: 0,
            gid: 0,
            cuid: 0,
            cgid: 0,
            mode: 0o666,
            __seq: 0,
            __pad1: 0,
            __pad2: 0,
            __pad3: 0,
        }
    }
}

/// System V 消息队列
pub struct SysvMsgQueue {
    /// 队列 ID
    pub _id: usize,
    /// IPC key
    pub key: usize,
    /// 队列状态
    pub ds: MsqidDs,
    /// 消息列表 (类型, 数据)
    pub messages: VecDeque<(i64, Vec<u8>)>,
    /// 已标记删除
    pub removed: bool,
    /// 创建者 uid
    pub creator_uid: u32,
    /// 创建者 gid
    pub _creator_gid: u32,
    /// 创建者 PID
    pub creator_pid: usize,
}

lazy_static! {
    /// 全局消息队列注册表（POSIX 消息队列）
    pub static ref MQUEUE_REGISTRY: SpinLock<BTreeMap<String, Arc<SpinLock<MqueueInner>>>> =
        SpinLock::new(BTreeMap::new());
    /// 全局 System V 消息队列注册表（System V 消息队列）
    pub static ref MSG_REGISTRY: SpinLock<BTreeMap<usize, SysvMsgQueue>> =
        SpinLock::new(BTreeMap::new());
    /// 下一个可用的消息队列 ID（System V 消息队列使用）
    pub static ref MSG_NEXT_ID: SpinLock<usize> =
        SpinLock::new(0);
    /// 消息队列 key 到 ID 的映射（System V 消息队列使用）
    pub static ref MSG_KEY_MAP: SpinLock<BTreeMap<usize, usize>> =  // key → id
        SpinLock::new(BTreeMap::new());
}

impl Mqueue {
    /// 创建或打开消息队列
    pub fn new(name: &str, flags: i32, _mode: u32, attr: Option<&MqAttr>) -> Result<Self, isize> {
        const O_CREAT: i32 = 0o100;
        const O_EXCL: i32 = 0o200;
        const O_NONBLOCK: i32 = 0x800;
        let create = flags & O_CREAT != 0;
        let excl = flags & O_EXCL != 0;
        let nonblock = flags & O_NONBLOCK != 0;

        let mut registry = MQUEUE_REGISTRY.lock();
        let default_attr = MqAttr::default();
        let mq_attr = attr.unwrap_or(&default_attr);

        if create {
            if registry.contains_key(name) {
                if excl {
                    return Err(-EEXIST); 
                }
                let inner = registry.get(name).unwrap().clone();
                inner.lock().nonblock = nonblock;
                return Ok(Mqueue { inner });
            }
            if mq_attr.mq_maxmsg <= 0 || mq_attr.mq_msgsize <= 0 {
                return Err(-EINVAL);
            }
            let inner = Arc::new(
                SpinLock::new(MqueueInner {
                    name: String::from(name),
                    attr: *mq_attr,
                    messages: VecDeque::new(),
                    nonblock,
                    unlinked: false,
                })
            );
            registry.insert(String::from(name), inner.clone());
            Ok(Mqueue { inner })
        } else {
            match registry.get(name) {
                Some(inner) => {
                    inner.lock().nonblock = nonblock;
                    Ok(Mqueue { inner: inner.clone() })
                }
                None => Err(-ENOENT),
            }
        }
    }

    /// 删除消息队列
    pub fn unlink(name: &str) -> isize {
        let mut registry = MQUEUE_REGISTRY.lock();
        if registry.contains_key(name) {
            registry.get(name).unwrap().lock().unlinked = true;
        }
        registry.remove(name);
        0
    }

    /// 发送消息
    pub fn send(&self, msg: &[u8], prio: u32) -> isize {
        loop {
            let mut inner = self.inner.lock();
            if inner.unlinked {
                return -EINVAL;
            }
            if inner.messages.len() < inner.attr.mq_maxmsg as usize {
                inner.messages.push_back((msg.to_vec(), prio));
                let cur = inner.messages.len() as i64;
                inner.attr.mq_curmsgs = cur;
                return 0;
            }
            if inner.nonblock {
                return -EAGAIN;
            }
            drop(inner);
            suspend_current_and_run_next();
        }
    }

    /// 接收消息
    pub fn receive(&self, buf: &mut [u8]) -> isize {
        loop {
            let mut inner = self.inner.lock();
            if !inner.messages.is_empty() {
                let (data, _prio) = inner.messages.pop_front().unwrap();
                let copy_len = core::cmp::min(data.len(), buf.len());
                buf[..copy_len].copy_from_slice(&data[..copy_len]);
                let cur = inner.messages.len() as i64;
                inner.attr.mq_curmsgs = cur;
                return copy_len as isize;
            }
            if inner.unlinked {
                return -EINVAL;
            }
            if inner.nonblock {
                return -EAGAIN;
            }
            drop(inner);
            suspend_current_and_run_next();
        }
    }
}

impl File for Mqueue {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let total = buf.buffers.iter().map(|s| s.len()).sum();
        let mut tmp = vec![0u8; total];
        let result = self.receive(&mut tmp);
        if result <= 0 { return 0; }
        let len = result as usize;
        let mut off = 0;
        for slice in buf.buffers.iter_mut() {
            let n = core::cmp::min(slice.len(), len - off);
            slice[..n].copy_from_slice(&tmp[off..off + n]);
            off += n;
            if off >= len { break; }
        }
        len
    }
    fn write(&self, buf: UserBuffer) -> usize {
        let mut tmp = vec![];
        for slice in buf.buffers.iter() { tmp.extend(slice.iter().copied()); }
        let len = tmp.len();
        match self.send(&tmp, 0) { 0 => len, _ => 0 }
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// 清理指定 PID 创建的所有消息队列（进程退出时调用）
pub fn cleanup_msg_queues(pid: usize) {
    let mut registry = MSG_REGISTRY.lock();
    let mut key_map = MSG_KEY_MAP.lock();
    let to_remove: Vec<(usize, usize)> = registry
        .iter()
        .filter(|(_, q)| q.creator_pid == pid)
        .map(|(id, q)| (*id, q.key))
        .collect();
    for (id, key) in to_remove {
        registry.remove(&id);
        key_map.remove(&key);
    }
}

/// 分配新的消息队列 ID（System V 消息队列使用）
pub fn alloc_msgid() -> usize {
    let mut next = MSG_NEXT_ID.lock();
    let id = *next;
    *next = id.wrapping_add(1);
    id
}

/// 检查用户态指针是否在合法范围
pub fn valid_user_ptr<T>(ptr: *const T, len: usize) -> bool {
    if ptr.is_null() && len > 0 {
        return false;
    }
    let addr = ptr as usize;
    // RISC-V Sv39 用户空间上限
    addr < (1 << 38) && (addr + len) < (1 << 38)
}

/// 安全读取用户态结构体
pub fn safe_read_user<T: Copy>(ptr: *const T) -> Result<T, isize> {
    if ptr.is_null() || !valid_user_ptr(ptr, core::mem::size_of::<T>()) {
        return Err(-EFAULT);
    }
    let bufs = current_process().inner_exclusive_access().memory_set.translated_byte_buffer(ptr as *const u8, core::mem::size_of::<T>(), 0);
    let mut tmp = core::mem::MaybeUninit::<T>::uninit();
    let dst = tmp.as_mut_ptr() as *mut u8;
    let mut off = 0;
    for slice in &bufs {
        let n = core::cmp::min(slice.len(), core::mem::size_of::<T>() - off);
        unsafe { core::ptr::copy_nonoverlapping(slice.as_ptr(), dst.add(off), n); }
        off += n;
        if off >= core::mem::size_of::<T>() { break; }
    }
    Ok(unsafe { tmp.assume_init() })
}
