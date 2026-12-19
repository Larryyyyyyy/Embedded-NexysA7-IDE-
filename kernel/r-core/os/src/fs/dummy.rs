//! 占位文件 —— 用于未完整实现子系统（perf/bpf/io_uring 等）返回有效 fd

use super::File;
use crate::mm::UserBuffer;

/// 占位文件：可读写但不做实际操作
pub struct DummyFile {
    writable: bool,
}

unsafe impl Send for DummyFile {}
unsafe impl Sync for DummyFile {}

impl DummyFile {
    /// 创建只读占位文件
    pub fn new_readonly() -> Self {
        Self { writable: false }
    }
    /// 创建可读写占位文件
    pub fn new_readwrite() -> Self {
        Self { writable: true }
    }
}

impl File for DummyFile {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { self.writable }
    fn read(&self, _buf: UserBuffer) -> usize { 0 }
    fn write(&self, buf: UserBuffer) -> usize { buf.len() }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}
