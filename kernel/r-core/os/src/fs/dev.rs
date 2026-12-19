//! /dev 设备文件系统
//!
//! 在 syscall 层面拦截 /dev 路径，不依赖磁盘数据。
//! 提供 /dev/null、/dev/ttyS0 等基本设备节点。

use super::File;
use crate::mm::UserBuffer;
use crate::console::putchar;
use crate::sync::SpinLock;
use crate::syscall::errno::*;
use alloc::collections::vec_deque::VecDeque;
use alloc::sync::Arc;

/// /dev/null — 丢弃所有写入，读取返回 EOF
pub struct DevNull;

impl File for DevNull {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, _buf: UserBuffer) -> usize { 0 }
    fn write(&self, buf: UserBuffer) -> usize { buf.len() }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// /dev/ttyS0 — 测试用串口：不等待真实输入，直接返回假密码
pub struct DevTtyS0 {
    offset: SpinLock<usize>,
}

impl File for DevTtyS0 {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut user_buf: UserBuffer) -> usize {
        assert_eq!(user_buf.len(), 1);
        /// 假密码，逐字符输出，最后跟换行
        const FAKE_PASSWORD: &[u8] = b"test\n";
        let mut offset = self.offset.lock();
        let ch = FAKE_PASSWORD[*offset % FAKE_PASSWORD.len()];
        *offset = (*offset + 1) % FAKE_PASSWORD.len();
        unsafe {
            user_buf.buffers[0].as_mut_ptr().write_volatile(ch);
        }
        1
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        // 测试环境：写到控制台便于调试
        for buffer in user_buf.buffers.iter() {
            for &byte in buffer.iter() {
                putchar(byte as u8);
            }
        }
        user_buf.len()
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// /dev/zero - 可以随意写, 但读只会返回0
pub struct DevZero;

impl DevZero {
    pub fn new() -> Self {
        Self {}
    }
}

impl File for DevZero {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut user_buf: UserBuffer) -> usize {
        let mut read = 0;
        for buffer in user_buf.buffers.iter_mut() {
            for byte in buffer.iter_mut() {
                *byte = 0;
                read += 1;
            }
        }
        read
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        let mut written = 0;
        for buffer in user_buf.buffers.iter() {
            written += buffer.len();
        }
        written
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// /dev/urandom - 返回随机数
pub struct DevURandom {
    state: SpinLock<u64>,
}

impl DevURandom {
    pub fn new() -> Self {
        Self {
            state: SpinLock::new(0x123456789ABCDEF0u64),
        }
    }
}

impl File for DevURandom {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true } // 允许写入来重置种子 (reseed)
    fn read(&self, mut user_buf: UserBuffer) -> usize {
        let mut state = self.state.lock();
        let mut written = 0;
        for buffer in user_buf.buffers.iter_mut() {
            for byte in buffer.iter_mut() {
                // Xorshift64 算法
                let mut x = *state;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *state = x;
                // 取低8位作为随机字节
                *byte = (x & 0xFF) as u8;
                written += 1;
            }
        }
        written
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        let mut state = self.state.lock();
        for buffer in user_buf.buffers.iter() {
            for &byte in buffer.iter() {
                *state ^= byte as u64;
            }
        }
        user_buf.len()
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// /dev/shm/... - 共享内存文件系统
pub struct DevShm {
    pub buffer: Arc<SpinLock<VecDeque<u8>>>,
}

impl DevShm {
    pub fn new() -> Self {
        Self { buffer: Arc::new(SpinLock::new(VecDeque::new())) }
    }
}

impl File for DevShm {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut user_buf: UserBuffer) -> usize {
        let mut written = 0;
        for buffer in user_buf.buffers.iter_mut() {
            for byte in buffer.iter_mut() {
                let mut buffer = self.buffer.lock();
                *byte = buffer.pop_front().unwrap_or(0);
                written += 1;
            }
        }
        written
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        for buffer in user_buf.buffers.iter() {
            for &byte in buffer.iter() {
                let mut buffer = self.buffer.lock();
                buffer.push_back(byte);
            }
        }
        user_buf.len()
    }
    fn write_any(&self, buf: &[u8]) -> usize {
        for &byte in buf {
            let mut buffer = self.buffer.lock();
            buffer.push_back(byte);
        }
        buf.len()
    }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// /dev/netctl — Nexys A7 AXI Ethernet 状态读取与运行时配置节点
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub struct DevNetCtl {
    offset: SpinLock<usize>,
}

#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
impl DevNetCtl {
    /// 创建 `/dev/netctl` 文件句柄
    pub fn new() -> Self {
        Self { offset: SpinLock::new(0) }
    }
}

#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
impl File for DevNetCtl {
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { true }
    fn read(&self, mut user_buf: UserBuffer) -> usize {
        let data = crate::net::format_status_text().into_bytes();
        let mut off = self.offset.lock();
        if *off >= data.len() {
            return 0;
        }
        let mut copied = 0usize;
        for slice in user_buf.buffers.iter_mut() {
            let rem = data.len() - (*off + copied);
            if rem == 0 {
                break;
            }
            let n = slice.len().min(rem);
            slice[..n].copy_from_slice(&data[*off + copied..*off + copied + n]);
            copied += n;
        }
        *off += copied;
        copied
    }
    fn write(&self, user_buf: UserBuffer) -> usize {
        let mut raw = alloc::vec::Vec::new();
        for slice in user_buf.buffers.iter() {
            raw.extend_from_slice(slice);
        }
        let total = raw.len();
        if let Ok(cmd) = core::str::from_utf8(&raw) {
            let _ = crate::net::apply_control_command(cmd);
        }
        total
    }
    fn write_any(&self, buf: &[u8]) -> usize {
        if let Ok(cmd) = core::str::from_utf8(buf) {
            let _ = crate::net::apply_control_command(cmd);
        }
        buf.len()
    }
    fn as_any(&self) -> &dyn core::any::Any { self }
}

/// 尝试打开 /dev 路径，不是 /dev 返回 Err(-ENOENT)
pub fn open_dev(path: &str) -> Result<Arc<dyn File + Send + Sync>, isize> {
    let normalized = if path.len() > 1 && path.ends_with('/') {
        &path[..path.len() - 1]
    } else {
        path
    };
    let dir = normalized.rfind('/').map(|idx| &normalized[..idx]).unwrap_or("/");
    if dir == "/dev/shm" {
        return Ok(super::arc_file(DevShm::new()));
    }
    match dir {
        "/dev/null" | "/dev/ttyS0" | "/dev/urandom" | "/dev/zero" | "/dev/netctl" => {
            return Err(-ENOTDIR);
        }
        _ => {}
    }
    match normalized {
        "/dev/null" => Ok(super::arc_file(DevNull)),
        "/dev/ttyS0" => Ok(super::arc_file(DevTtyS0 {
            offset: SpinLock::new(0),
        })),
        "/dev/urandom" => Ok(super::arc_file(DevURandom::new())),
        "/dev/zero" => Ok(super::arc_file(DevZero::new())),
        #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
        "/dev/netctl" => Ok(super::arc_file(DevNetCtl::new())),
        _ => Err(-ENOENT),
    }
}
