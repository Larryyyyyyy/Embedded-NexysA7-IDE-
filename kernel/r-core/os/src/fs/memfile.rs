//! memfd_create 实现：匿名内存文件

use super::File;
use crate::mm::UserBuffer;
use crate::sync::SpinLock;
use alloc::vec::Vec;

/// 匿名内存文件，用于 memfd_create
pub struct MemFile {
    offset: SpinLock<usize>,
    data: SpinLock<Vec<u8>>,
}

impl MemFile {
    /// 创建空的 MemFile
    pub fn new() -> Self {
        Self {
            offset: SpinLock::new(0),
            data: SpinLock::new(Vec::new()),
        }
    }
}

impl File for MemFile {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let data = self.data.lock();
        let remaining = &data[*offset..];
        let mut copied = 0;
        for slice in buf.buffers.iter_mut() {
            let to_copy = core::cmp::min(slice.len(), remaining.len() - copied);
            if to_copy == 0 { break; }
            slice[..to_copy].copy_from_slice(&remaining[copied..copied + to_copy]);
            copied += to_copy;
        }
        *offset += copied;
        copied
    }
    fn write(&self, buf: UserBuffer) -> usize {
        let mut offset = self.offset.lock();
        let mut data = self.data.lock();
        let mut copied = 0;
        for slice in buf.buffers.iter() {
            let pos = *offset;
            if pos + slice.len() > data.len() {
                data.resize(pos + slice.len(), 0);
            }
            data[pos..pos + slice.len()].copy_from_slice(slice);
            copied += slice.len();
            *offset += slice.len();
        }
        copied
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}
