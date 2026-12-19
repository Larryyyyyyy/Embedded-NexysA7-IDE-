//! 进程文件标识符实现

use super::File;
use crate::mm::UserBuffer;
use crate::task::ProcessControlBlock;
use alloc::sync::Arc;

/// 指向某个进程控制块的虚拟文件
pub struct PidFile {
    /// 只要这个 PidFile 活着，目标进程的就绝不会被释放
    pub process: Arc<ProcessControlBlock>,
}

impl PidFile {
    /// 创建实例
    pub fn new(process: Arc<ProcessControlBlock>) -> Self {
        Self { process }
    }
}

impl File for PidFile {
    fn readable(&self) -> bool { false }
    fn writable(&self) -> bool { false }
    fn read(&self, buf: UserBuffer) -> usize { buf.len() }
    fn write(&self, buf: UserBuffer) -> usize { buf.len() }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}
