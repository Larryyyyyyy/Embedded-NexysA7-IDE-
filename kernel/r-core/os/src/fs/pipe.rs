use super::File;
use crate::mm::UserBuffer;
use crate::task::{current_task, TaskControlBlock, TaskStatus, block_current_and_run_next_if_blocking, wakeup_task, current_add_signal, SignalFlags};
use crate::timer::{add_timer, get_time_us, remove_timer};
use crate::sync::SpinLock;
use crate::syscall::errno::{EAGAIN, EPIPE, ERESTARTSYS};
use core::sync::atomic::{AtomicBool, Ordering};
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;

/// IPC pipe
pub struct Pipe {
    readable: bool,
    writable: bool,
    is_nonblock: AtomicBool,
    buffer: Arc<SpinLock<PipeRingBuffer>>,
}

static PIPE_ID_COUNTER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl Pipe {
    /// create readable pipe
    pub fn read_end_with_buffer(buffer: Arc<SpinLock<PipeRingBuffer>>) -> Self {
        Self {
            readable: true,
            writable: false,
            is_nonblock: AtomicBool::new(false),
            buffer,
        }
    }
    /// create writable pipe
    pub fn write_end_with_buffer(buffer: Arc<SpinLock<PipeRingBuffer>>) -> Self {
        Self {
            readable: false,
            writable: true,
            is_nonblock: AtomicBool::new(false),
            buffer,
        }
    }
    /// have sth to read
    pub fn have_sth_to_read(&self) -> bool {
        if !self.readable {
            return false;
        }
        let ring_buffer = self.buffer.lock();
        ring_buffer.available_read() > 0 || ring_buffer.all_write_ends_closed()
    }
    /// have sth to write
    pub fn have_sth_to_write(&self) -> bool {
        if !self.writable {
            return false;
        }
        let ring_buffer = self.buffer.lock();
        ring_buffer.available_write() > 0
    }
    /// set block or not
    pub fn set_is_nonblock(&self, is_nonblock: bool) {
        self.is_nonblock.store(is_nonblock, Ordering::Relaxed);
    }
}

const RING_BUFFER_SIZE: usize = 65536; // 64KB，匹配 Linux 默认管道容量

#[derive(Copy, Clone, PartialEq)]
enum RingBufferStatus {
    Full,
    Empty,
    Normal,
}

pub struct PipeRingBuffer {
    arr: Vec<u8>,
    head: usize,
    tail: usize,
    status: RingBufferStatus,
    write_end: Option<Weak<Pipe>>,
    read_end: Option<Weak<Pipe>>,
    #[allow(dead_code)]
    pipe_id: u64,
    /// 等待读取的任务（pipe 空时 reader 阻塞于此）
    read_waiters: Vec<Weak<TaskControlBlock>>,
    /// 等待写入的任务（pipe 满时 writer 阻塞于此）
    write_waiters: Vec<Weak<TaskControlBlock>>,
}

impl PipeRingBuffer {
    pub fn new() -> Self {
        Self {
            arr: vec![0; RING_BUFFER_SIZE],
            head: 0,
            tail: 0,
            status: RingBufferStatus::Empty,
            write_end: None,
            read_end: None,
            pipe_id: PIPE_ID_COUNTER.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            read_waiters: Vec::new(),
            write_waiters: Vec::new(),
        }
    }
    pub fn set_write_end(&mut self, write_end: &Arc<Pipe>) {
        self.write_end = Some(Arc::downgrade(write_end));
    }
    pub fn set_read_end(&mut self, read_end: &Arc<Pipe>) {
        self.read_end = Some(Arc::downgrade(read_end));
    }
    pub fn write_byte(&mut self, byte: u8) {
        self.status = RingBufferStatus::Normal;
        self.arr[self.tail] = byte;
        self.tail = (self.tail + 1) % RING_BUFFER_SIZE;
        if self.tail == self.head {
            self.status = RingBufferStatus::Full;
        }
    }
    pub fn read_byte(&mut self) -> u8 {
        self.status = RingBufferStatus::Normal;
        let c = self.arr[self.head];
        self.head = (self.head + 1) % RING_BUFFER_SIZE;
        if self.head == self.tail {
            self.status = RingBufferStatus::Empty;
        }
        c
    }
    pub fn available_read(&self) -> usize {
        if self.status == RingBufferStatus::Empty {
            0
        } else if self.tail > self.head {
            self.tail - self.head
        } else {
            self.tail + RING_BUFFER_SIZE - self.head
        }
    }
    pub fn available_write(&self) -> usize {
        if self.status == RingBufferStatus::Full {
            0
        } else {
            RING_BUFFER_SIZE - self.available_read()
        }
    }
    pub fn all_write_ends_closed(&self) -> bool {
        self.write_end.as_ref().unwrap().upgrade().is_none()
    }
    pub fn all_read_ends_closed(&self) -> bool {
        self.read_end.as_ref().map_or(true, |w| w.upgrade().is_none())
    }
}

fn enqueue_waiter(waiters: &mut Vec<Weak<TaskControlBlock>>, task: &Arc<TaskControlBlock>) {
    if waiters.iter().any(|w| match w.upgrade() {
        Some(t) => Arc::ptr_eq(&t, task),
        None => false,
    }) {
        return;
    }
    waiters.push(Arc::downgrade(task));
}

/// 写端被销毁时，唤醒阻塞中的读端（否则读端永远等不到 EOF）
/// 读端被销毁时，唤醒阻塞中的写端（否则写端永远阻塞）
impl Drop for Pipe {
    fn drop(&mut self) {
        let mut ring_buffer = self.buffer.lock();
        let waiters = if self.writable {
            &mut ring_buffer.read_waiters
        } else {
            &mut ring_buffer.write_waiters
        };
        let mut to_wake = Vec::new();
        while !waiters.is_empty() {
            if let Some(task) = waiters.remove(0).upgrade() {
                let inner = task.inner_exclusive_access();
                let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
                drop(inner);
                if !skip {
                    to_wake.push(task);
                }
            }
        }
        drop(ring_buffer);
        for task in to_wake {
            wakeup_task(task);
        }
    }
}

impl File for Pipe {
    fn readable(&self) -> bool {
        self.readable
    }
    fn writable(&self) -> bool {
        self.writable
    }
    fn read(&self, buf: UserBuffer) -> usize {
        trace!("kernel: Pipe::read");
        assert!(self.readable());
        let mut buf_iter = buf.into_iter();
        let mut already_read = 0usize;
        loop {
            let mut ring_buffer = self.buffer.lock();
            let loop_read = ring_buffer.available_read();
            if loop_read == 0 {
                if ring_buffer.all_write_ends_closed() {
                    return already_read;
                }
                if already_read > 0 {
                    return already_read;
                }
                let is_nonblock = self.is_nonblock.load(Ordering::Relaxed);
                if is_nonblock {
                    return (-EAGAIN) as usize;
                }
                // 设置 waker + Blocking 状态后释放锁，防止竞态丢唤醒
                let task = current_task().unwrap();
                enqueue_waiter(&mut ring_buffer.read_waiters, &task);
                {
                    let mut task_inner = task.inner_exclusive_access();
                    task_inner.task_status = TaskStatus::Blocking;
                }
                drop(ring_buffer);
                add_timer(get_time_us() + 50_000, task.clone());
                block_current_and_run_next_if_blocking();
                remove_timer(task.clone());
                if current_task().unwrap().has_pending_signals() {
                    if already_read > 0 {
                        return already_read;
                    }
                    return (-ERESTARTSYS) as usize;
                }
                continue;
            }
            for _ in 0..loop_read {
                if let Some(byte_ref) = buf_iter.next() {
                    unsafe {
                        *byte_ref = ring_buffer.read_byte();
                    }
                    already_read += 1;
                } else {
                    break;
                }
            }
            let mut writer_to_wake = None;
            while !ring_buffer.write_waiters.is_empty() {
                if let Some(t) = ring_buffer.write_waiters.remove(0).upgrade() {
                    let inner = t.inner_exclusive_access();
                    let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
                    drop(inner);
                    if !skip {
                        writer_to_wake = Some(t);
                        break;
                    }
                }
            }
            let mut reader_to_wake = None;
            if ring_buffer.available_read() > 0 {
                while !ring_buffer.read_waiters.is_empty() {
                    if let Some(t) = ring_buffer.read_waiters.remove(0).upgrade() {
                        let inner = t.inner_exclusive_access();
                        let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
                        drop(inner);
                        if !skip {
                            reader_to_wake = Some(t);
                            break;
                        }
                    }
                }
            }
            drop(ring_buffer);
            if let Some(task) = writer_to_wake {
                wakeup_task(task);
            }
            if let Some(task) = reader_to_wake {
                wakeup_task(task);
            }
            return already_read;
        }
    }
    fn write(&self, buf: UserBuffer) -> usize {
        trace!("kernel: Pipe::write");
        assert!(self.writable());
        let want_to_write = buf.len();
        let mut buf_iter = buf.into_iter();
        let mut already_write = 0usize;
        loop {
            let mut ring_buffer = self.buffer.lock();
            if ring_buffer.all_read_ends_closed() {
                current_add_signal(SignalFlags::SIGPIPE);
                if already_write > 0 {
                    return already_write;
                }
                return (-EPIPE) as usize;
            }
            let loop_write = ring_buffer.available_write();
            if loop_write == 0 {
                let is_nonblock = self.is_nonblock.load(Ordering::Relaxed);
                if is_nonblock {
                    if already_write > 0 {
                        return already_write;
                    }
                    return (-EAGAIN) as usize;
                }
                let task = current_task().unwrap();
                enqueue_waiter(&mut ring_buffer.write_waiters, &task);
                {
                    let mut task_inner = task.inner_exclusive_access();
                    task_inner.task_status = TaskStatus::Blocking;
                }
                drop(ring_buffer);
                add_timer(get_time_us() + 50_000, task.clone());
                block_current_and_run_next_if_blocking();
                remove_timer(task.clone());
                if current_task().unwrap().has_pending_signals() {
                    if already_write > 0 {
                        return already_write;
                    }
                    return (-ERESTARTSYS) as usize;
                }
                continue;
            }
            for _ in 0..loop_write {
                if let Some(byte_ref) = buf_iter.next() {
                    let byte = unsafe { *byte_ref };
                    ring_buffer.write_byte(byte);
                    already_write += 1;
                    if already_write == want_to_write {
                        let mut waker_to_wake = None;
                        while !ring_buffer.read_waiters.is_empty() {
                            if let Some(t) = ring_buffer.read_waiters.remove(0).upgrade() {
                                let inner = t.inner_exclusive_access();
                                let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
                                drop(inner);
                                if !skip {
                                    waker_to_wake = Some(t);
                                    break;
                                }
                            }
                        }
                        drop(ring_buffer);
                        if let Some(task) = waker_to_wake {
                            wakeup_task(task);
                        }
                        return want_to_write;
                    }
                } else {
                    return already_write;
                }
            }
            let mut waker_to_wake = None;
            while !ring_buffer.read_waiters.is_empty() {
                if let Some(t) = ring_buffer.read_waiters.remove(0).upgrade() {
                    let inner = t.inner_exclusive_access();
                    let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
                    drop(inner);
                    if !skip {
                        waker_to_wake = Some(t);
                        break;
                    }
                }
            }
            drop(ring_buffer);
            if let Some(task) = waker_to_wake {
                wakeup_task(task);
            }
        }
    }
    fn write_any(&self, buf: &[u8]) -> usize { buf.len() }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
}

/// Return (read_end, write_end)
pub fn make_pipe() -> (Arc<Pipe>, Arc<Pipe>) {
    trace!("kernel: make_pipe");
    let buffer = Arc::new(SpinLock::new(PipeRingBuffer::new()));
    let read_end = Arc::new(Pipe::read_end_with_buffer(buffer.clone()));
    let write_end = Arc::new(Pipe::write_end_with_buffer(buffer.clone()));
    buffer.lock().set_write_end(&write_end);
    buffer.lock().set_read_end(&read_end);
    (read_end, write_end)
}
