//! fanotify 是 Linux 内核提供的一个文件系统事件通知机制，允许用户空间程序监控文件系统事件（如文件访问、修改、删除等）。它通过 fanotify_group 和 fanotify_mark 来管理监听的文件或目录，并在事件发生时将事件信息推送到用户空间

use crate::mm::UserBuffer;
use crate::sync::SpinLock;
use crate::task::current_process;
use super::File;
use alloc::{vec::Vec, sync::{Weak, Arc}};
use lazy_static::lazy_static;

const FAN_METADATA_VERSION: u8 = 3;

/// fanotify 事件元数据结构（与 Linux struct fanotify_event_metadata 兼容）
#[repr(C)]
#[derive(Clone, Debug)]
pub struct FanotifyEventMeta {
    event_len: u32,
    vers: u8,
    reserved: u8,
    metadata_len: u16,
    mask: u64,
    fd: i32,
    pid: i32,
}

impl FanotifyEventMeta {
    fn new(mask: u64, pid: i32) -> Self {
        Self {
            event_len: core::mem::size_of::<Self>() as u32,
            vers: FAN_METADATA_VERSION,
            reserved: 0,
            metadata_len: core::mem::size_of::<Self>() as u16,
            mask,
            fd: -1, // 不提供事件关联的 fd
            pid,
        }
    }
}

/// fanotify 监听组
pub struct FanotifyGroup {
    /// 事件队列
    pub events: SpinLock<Vec<FanotifyEventMeta>>,
    /// 标记列表：(ino, mask)
    pub marks: SpinLock<Vec<(u32, u64)>>,
}

/// fanotify 文件描述符（用户态 read 读取事件）
pub struct FanotifyFile {
    /// 所属监听组
    pub group: Arc<FanotifyGroup>,
}

impl FanotifyFile {
    /// 创建新的 fanotify fd
    pub fn new(group: Arc<FanotifyGroup>) -> Self {
        Self { group }
    }
}

lazy_static! {
    /// 全局只记录【弱引用】，不持有所有权。
    pub static ref FANOTIFY_GROUPS: SpinLock<Vec<Weak<FanotifyGroup>>> =
        SpinLock::new(Vec::new());
}

/// 向所有匹配的 fanotify 实例推送事件
///
/// `self_ino`: 被操作文件自身的 inode 号
/// `parent_ino`: 被操作文件的父目录 inode 号（可能为 0）
/// `event_mask`: 事件掩码（FAN_ACCESS / FAN_MODIFY / FAN_OPEN / FAN_CLOSE_WRITE / FAN_CLOSE_NOWRITE）
pub fn fanotify_push_event(self_ino: u32, parent_ino: u32, event_mask: u64) {
    const FAN_EVENT_ON_CHILD: u64 = 0x08000000;
    let pid = current_process().getpid() as i32;
    let mut groups = FANOTIFY_GROUPS.lock();
    groups.retain(|weak_group| {
        // 尝试将弱引用提升为强引用 Arc
        if let Some(group) = weak_group.upgrade() {
            // 提升成功，说明这个监听实例还活着，开始检查它的 marks
            let marks = group.marks.lock();
            let mut events = group.events.lock();
            for (marked_ino, mark_mask) in marks.iter() {
                // FAN_EVENT_ON_CHILD: 匹配子文件（通过父目录 ino 匹配）
                // 否则：精确匹配文件自身 ino
                let matched = if mark_mask & FAN_EVENT_ON_CHILD != 0 {
                    parent_ino == *marked_ino
                } else {
                    self_ino == *marked_ino
                };
                if matched && (mark_mask & event_mask != 0) {
                    events.push(FanotifyEventMeta::new(event_mask, pid));
                }
            }
            true
        } else {
            false
        }
    });
}

impl File for FanotifyFile {
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        false
    }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut events = self.group.events.lock();
        if events.is_empty() {
            return 0;
        }
        let meta_size = core::mem::size_of::<FanotifyEventMeta>();
        let max_count = buf.len() / meta_size;
        let count = events.len().min(max_count);
        if count == 0 {
            return 0;
        }
        let drained: Vec<FanotifyEventMeta> = events.drain(..count).collect();
        drop(events);
        let total_bytes = count * meta_size;
        let src = unsafe {
            core::slice::from_raw_parts(
                drained.as_ptr() as *const u8,
                total_bytes,
            )
        };
        let mut offset = 0;
        for slice in buf.buffers.iter_mut() {
            let end = (offset + slice.len()).min(total_bytes);
            slice.copy_from_slice(&src[offset..end]);
            offset = end;
        }
        total_bytes
    }
    fn write(&self, _buf: UserBuffer) -> usize {
        // 这个文件不存在写
        0
    }
    fn write_any(&self, _buf: &[u8]) -> usize { 0 }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}
