//! Implementation of  [`ProcessControlBlock`]

use super::cred::Cred;
use super::id::RecycleAllocator;
use super::manager::insert_into_pid2process;
use super::TaskControlBlock;
use super::{add_task, SignalFlags};
use super::{pid_alloc, PidHandle};
use super::{InterpMemCache, ElfMemCache};
use crate::config::{PAGE_SIZE, USER_HEAP_SIZE};
use crate::fs::dcache::{Dentry, ROOT_DENTRY};
use crate::fs::{EpollEvent, File, Stdin, Stdout};
use crate::mm::{translated_refmut, MemorySet, VirtAddr, VirtPageNum, MapPermission};
#[cfg(target_arch = "riscv64")]
use crate::cpu::current_hart_id;
#[cfg(target_arch = "riscv64")]
use crate::mm::KERNEL_SPACE;
use crate::cpu::select_hart;
use crate::sync::{Condvar, Mutex, Semaphore, SpinLock, SpinLockGuard};
use crate::timer::TimeVal;
use crate::trap::{trap_handler, TrapContext};
use crate::task::{RLIM_INFINITY, RLIMIT_FSIZE, RLIMIT_NOFILE, RLIMIT_SIGPENDING, RLIMIT_STACK, RLimit, SigAction, current_process, current_task, exit_robust_list, futex_wake_clear_child_tid, remove_inactive_task, TaskStatus};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::{format, vec};
use alloc::vec::Vec;

fn align_up(addr: usize, align: usize) -> usize {
    if align <= 1 {
        addr
    } else {
        (addr + align - 1) & !(align - 1)
    }
}

#[allow(unused)]
#[derive(Clone)]
pub struct FileBackedMapping {
    pub start: usize,
    pub len: usize,
    pub file_offset: usize,
    pub map_shared: bool,
    pub file: Arc<dyn File + Send + Sync>,
}

/// Resource usage statistics for a process
#[repr(C)]
#[derive(Copy, Clone)]
pub struct RUsage {
    /// 用户态 CPU 时间
    pub ru_utime: TimeVal,
    /// 内核态 CPU 时间
    pub ru_stime: TimeVal,
    /// padding
    pub padding: [u8; 112],
}

/// Process Control Block
pub struct ProcessControlBlock {
    /// immutable
    pub pid: PidHandle,
    /// mutable
    inner: SpinLock<ProcessControlBlockInner>,
}

/// Inner of Process Control Block
pub struct ProcessControlBlockInner {
    /// is zombie?
    pub is_zombie: bool,
    /// memory set(address space)
    pub memory_set: MemorySet,
    /// 初始堆顶
    pub base_brk: usize,
    /// 堆顶
    pub brk: usize,
    /// parent process
    pub parent: Option<Weak<ProcessControlBlock>>,
    /// children process
    pub children: Vec<Arc<ProcessControlBlock>>,
    /// exit code
    pub exit_code: i32,
    /// thread-group exit code, set once exit_group starts
    pub group_exit_code: Option<i32>,
    /// file descriptor table
    pub fd_table: Vec<Option<Arc<dyn File + Send + Sync>>>,
    /// fd flags（FD_CLOEXEC 等），与 fd_table 平行
    /// bit 0: FD_CLOEXEC, bit 11: O_NONBLOCK, bit 14: O_PATH
    pub fd_flags: Vec<u16>,
    /// 本进程的 epoll 实例 fd 集合（per-process，避免全局共享导致子进程 close 误删父进程注册）
    pub epoll_fds: BTreeSet<usize>,
    /// 本进程的 epoll 注册表：epfd -> (fd -> event)
    pub epoll_regs: BTreeMap<usize, BTreeMap<usize, EpollEvent>>,
    /// signal flags
    pub signals: SignalFlags,
    /// signal actions
    pub signals_action: [SigAction; 64],
    /// queued real-time signals (signum 32..=64)
    pub rt_pending: super::signal::RtPending,
    /// tasks(also known as threads)
    pub tasks: Vec<Option<Arc<TaskControlBlock>>>,
    /// task resource allocator
    pub task_res_allocator: RecycleAllocator,
    /// mutex list
    pub mutex_list: Vec<Option<Arc<dyn Mutex>>>,
    /// semaphore list
    pub semaphore_list: Vec<Option<Arc<Semaphore>>>,
    /// condvar list
    pub condvar_list: Vec<Option<Arc<Condvar>>>,
    /// whether enable deadlock detect
    pub enable_deadlock_detect: bool,
    /// thread request
    pub need: Vec<Vec<usize>>,
    /// 进程凭证（uid/gid/capabilities 等）
    pub cred: Cred,
    /// 进程组 id
    pub pgid: u32,
    /// 当前工作目录 dentry
    pub cwd: Arc<Dentry>,
    /// 根目录 dentry（".." 遍历上界），初始为文件系统根
    pub root: Arc<Dentry>,
    /// 当前进程名字
    pub name: String,
    /// 可执行文件路径（用于 /proc/self/exe）
    pub exe_path: String,
    /// 资源分配限制
    pub rlimits: [RLimit; 16],
    /// 用户态运行时间
    pub utime: usize,
    /// 内核态运行时间
    pub stime: usize,
    /// 包括子进程的用户态运行时间
    pub cutime: usize,
    /// 包括子进程的内核态运行时间
    pub cstime: usize,
    /// 上次切换两态时间
    pub change_time: usize,
    /// itimer: [(interval_sec, interval_usec, value_sec, value_usec, start_ms); 3]
    /// [ITIMER_REAL, ITIMER_VIRTUAL, ITIMER_PROF]
    pub itimers: [(i64, i64, i64, i64, u64); 3],
    /// 执行这个进程的命令
    pub cmdline: String,
    /// 信号 trampoline 页面虚拟地址（独立 R+X 页，非栈，符合 Linux 标准），0 表示未分配
    pub sigpage_addr: usize,
    /// nice 值（内核尺度 1~40，默认 20），用于 getpriority/setpriority
    pub nice: i32,
    /// 线程组 ID（tgid），getpid() 返回此值。主线程 tgid == pid，clone 的子线程继承父进程 tgid
    pub tgid: usize,
    /// I/O 优先级（ioprio），用于 ioprio_set/ioprio_get
    pub ioprio: u16,
    /// 这个进程属于的核。这个进程的线程都应该在这个核运行
    pub home_hart: usize,
    /// fork 后子进程标记：exec 前禁止 futex 等待（防多线程 fork 死锁）
    pub forked_child: bool,
}

/// fd_flags 中 O_PATH 标志位（bit 14）
pub const O_PATH_FD_FLAG: u16 = 0x4000;

impl ProcessControlBlockInner {
    #[allow(unused)]
    /// get the address of app's page table
    pub fn get_user_token(&self) -> usize {
        self.memory_set.token()
    }
    /// allocate a new file descriptor
    pub fn alloc_fd(&mut self) -> Option<usize> {
        let limit = self.rlimits[RLIMIT_NOFILE].rlim_cur as usize;
        debug!("[alloc_fd] table_len={}, limit={}", self.fd_table.len(), limit);
        if let Some(fd) = (0..self.fd_table.len()).find(|fd| self.fd_table[*fd].is_none()) {
            self.fd_flags[fd] = 0;
            Some(fd)
        } else if self.fd_table.len() < limit {
            self.fd_table.push(None);
            self.fd_flags.push(0);
            Some(self.fd_table.len() - 1)
        } else {
            debug!("[alloc_fd] REJECTED: table_len={}, limit={}", self.fd_table.len(), limit);
            None
        }
    }
    /// allocate a new task id
    pub fn alloc_tid(&mut self) -> usize {
        self.task_res_allocator.alloc()
    }
    /// deallocate a task id
    pub fn dealloc_tid(&mut self, tid: usize) {
        self.task_res_allocator.dealloc(tid)
    }
    /// the count of tasks(threads) in this process
    pub fn thread_count(&self) -> usize {
        self.tasks.len()
    }
    /// get a task with tid in this process
    pub fn get_task(&self, tid: usize) -> Option<Arc<TaskControlBlock>> {
        self.tasks.get(tid).and_then(|t| t.as_ref().cloned())
    }
    pub fn enqueue_signal(&mut self, flag: SignalFlags) {
        super::signal::enqueue_signal(&mut self.signals, &mut self.rt_pending, flag);
    }
    /// Queued RT signals on the process shared queue plus all threads
    pub fn rt_queued_total(&self) -> usize {
        let mut n = super::signal::rt_pending_total(&self.rt_pending);
        for task in self.tasks.iter().flatten() {
            n += super::signal::rt_pending_total(&task.inner_exclusive_access().rt_pending);
        }
        n
    }
    /// get a task with global tid
    pub fn get_global_task(&self, tid: usize) -> Option<Arc<TaskControlBlock>> {
        self.tasks.iter().find(|t| t.as_ref().map_or(false, |task| task.tid == tid))?.as_ref().cloned()
    }
}

impl ProcessControlBlock {
    /// inner_exclusive_access
    pub fn inner_exclusive_access(&self) -> SpinLockGuard<'_, ProcessControlBlockInner> {
        self.inner.lock()
    }
    /// Try to access process state without waiting on another hart.
    pub fn try_inner_exclusive_access(&self) -> Option<SpinLockGuard<'_, ProcessControlBlockInner>> {
        self.inner.try_lock()
    }
    /// home_hart
    pub fn home_hart(&self) -> usize {
        self.inner_exclusive_access().home_hart
    }
    /// new process from elf file
    /// 认为只有 initproc 会通过这种方式创建
    pub fn new(elf_data: &[u8]) -> Arc<Self> {
        trace!("kernel: ProcessControlBlock::new");
        // memory_set with elf program headers/trampoline/trap context/user stack
        let (memory_set, ustack_base, entry_point, base_brk, _tls_info) = MemorySet::from_elf(elf_data);
        // allocate a pid
        let pid_handle = pid_alloc();
        let pid_val = pid_handle.0;
        let mut rlimits = [RLimit { rlim_cur: RLIM_INFINITY, rlim_max: RLIM_INFINITY }; 16];
        rlimits[RLIMIT_FSIZE] = RLimit { rlim_cur: u64::MAX, rlim_max: u64::MAX };
        rlimits[RLIMIT_STACK] = RLimit { rlim_cur: 8 * 1024 * 1024, rlim_max: 8 * 1024 * 1024 };
        rlimits[RLIMIT_NOFILE] = RLimit { rlim_cur: 256, rlim_max: 4096 };
        rlimits[RLIMIT_SIGPENDING] = RLimit { rlim_cur: 31823, rlim_max: 31823 };
        let process = Arc::new(Self {
            pid: pid_handle,
            inner: SpinLock::new(ProcessControlBlockInner {
                is_zombie: false,
                memory_set,
                base_brk: base_brk,
                brk: base_brk,
                parent: None,
                children: Vec::new(),
                exit_code: 0,
                group_exit_code: None,
                fd_table: vec![
                    // 0 -> stdin
                    Some(Arc::new(Stdin)),
                    // 1 -> stdout
                    Some(Arc::new(Stdout)),
                    // 2 -> stderr
                    Some(Arc::new(Stdout)),
                ],
                fd_flags: vec![0, 0, 0],
                epoll_fds: BTreeSet::new(),
                epoll_regs: BTreeMap::new(),
                signals: SignalFlags::empty(),
                signals_action: [SigAction::default(); 64],
                rt_pending: [0; super::signal::RT_PENDING_SLOTS],
                itimers: [(0, 0, 0, 0, 0); 3],
                tasks: Vec::new(),
                task_res_allocator: RecycleAllocator::new(),
                mutex_list: Vec::new(),
                semaphore_list: Vec::new(),
                condvar_list: Vec::new(),
                enable_deadlock_detect: false,
                need: Vec::new(),
                cred: Cred::root(),
                pgid: 0,
                cwd: ROOT_DENTRY.clone(),
                root: ROOT_DENTRY.clone(),
                name: String::from("initproc"),
                exe_path: String::from("/"),
                rlimits: rlimits,
                utime: 0,
                stime: 0,
                cutime: 0,
                cstime: 0,
                change_time: 0,
                cmdline: String::from("./initproc"),
                sigpage_addr: 0,
                nice: 20,
                tgid: pid_val,
                ioprio: 0,
                home_hart: select_hart(),
                forked_child: false,
            })
        });
        // create a main thread, we should allocate ustack and trap_cx here
        let task = Arc::new(TaskControlBlock::new(
            Arc::clone(&process),
            ustack_base,
            true,
            true,
        ));
        trace!("new: Process {} 's first thread tid is {}", pid_val, task.tid);
        // prepare trap_cx of main thread
        let task_inner = task.inner_exclusive_access();
        let trap_cx = task_inner.get_trap_cx();
        let ustack_top = task_inner.res.as_ref().unwrap().ustack_top();
        let kstack_top = task.kstack.get_top();
        drop(task_inner);
        let user_token = process.inner_exclusive_access().memory_set.token();
        let mut user_sp = ustack_top;
        user_sp -= core::mem::size_of::<usize>(); 
        let argv_base = user_sp;
        *translated_refmut(user_token, argv_base as *mut usize) = 0;
        user_sp -= user_sp % core::mem::size_of::<usize>();
        #[cfg(target_arch = "riscv64")]
        {
            *trap_cx = TrapContext::app_init_context(
                entry_point,
                user_sp,
                KERNEL_SPACE.lock().token(),
                kstack_top,
                trap_handler as usize,
            );
            trap_cx.x[10] = 0;
            trap_cx.x[11] = argv_base;
        }
        #[cfg(target_arch = "loongarch64")]
        {
            *trap_cx = TrapContext::app_init_context(
                entry_point,
                user_sp,
                0,
                kstack_top,
                trap_handler as usize,
            );
            trap_cx.x[4] = 0;
            trap_cx.x[5] = argv_base;
        }
        // add main thread to the process
        let mut process_inner = process.inner_exclusive_access();
        process_inner.tasks.push(Some(Arc::clone(&task)));
        drop(process_inner);
        insert_into_pid2process(process.getpid(), Arc::clone(&process));
        // add main thread to scheduler
        add_task(task);
        process
    }
    fn parse_elf_all_info(&self, elf_data: &[u8]) -> Option<(usize, usize, usize, usize, usize)> {
        if elf_data.len() < 64 || elf_data[0..4] != [0x7F, b'E', b'L', b'F'] {
            return None;
        }
        let e_type = u16::from_le_bytes(elf_data[16..18].try_into().unwrap()) as usize;
        let e_entry = u64::from_le_bytes(elf_data[24..32].try_into().unwrap()) as usize;
        let e_phoff = u64::from_le_bytes(elf_data[32..40].try_into().unwrap()) as usize;
        let e_phentsize = u16::from_le_bytes(elf_data[54..56].try_into().unwrap()) as usize;
        let e_phnum = u16::from_le_bytes(elf_data[56..58].try_into().unwrap()) as usize;
        let mut phdr_va = 0;
        let mut fallback_vaddr = None;
        for i in 0..e_phnum {
            let ph_start = e_phoff + i * e_phentsize;
            if ph_start + e_phentsize > elf_data.len() {
                return None;
            }
            let ph_entry = &elf_data[ph_start..ph_start + e_phentsize];
            let p_type = u32::from_le_bytes(ph_entry[0..4].try_into().unwrap());
            let p_offset = u64::from_le_bytes(ph_entry[8..16].try_into().unwrap()) as usize;
            let p_vaddr = u64::from_le_bytes(ph_entry[16..24].try_into().unwrap()) as usize;
            if p_type == 6 {
                // PT_PHDR
                phdr_va = p_vaddr;
                break;
            } else if p_type == 1 && p_offset == 0 {
                // PT_LOAD fallback: program headers are at the start of the file
                fallback_vaddr = Some(p_vaddr + e_phoff);
            }
        }
        if phdr_va == 0 {
            if let Some(fb) = fallback_vaddr {
                phdr_va = fb;
            } else {
                return None;
            }
        }
        Some((e_type, e_entry, e_phentsize, e_phnum, phdr_va))
    }
    /// 解析 ELF 的 PT_INTERP 段，返回解释器路径
    pub(crate) fn parse_interp_info(&self, elf_data: &[u8]) -> Option<String> {
        if elf_data.len() < 64 || elf_data[0..4] != [0x7F, b'E', b'L', b'F'] {
            return None;
        }
        let e_phoff = u64::from_le_bytes(elf_data[32..40].try_into().unwrap()) as usize;
        let e_phentsize = u16::from_le_bytes(elf_data[54..56].try_into().unwrap()) as usize;
        let e_phnum = u16::from_le_bytes(elf_data[56..58].try_into().unwrap()) as usize;
        for i in 0..e_phnum {
            let ph_start = e_phoff + i * e_phentsize;
            if ph_start + e_phentsize > elf_data.len() {
                return None;
            }
            let ph_entry = &elf_data[ph_start..ph_start + e_phentsize];
            let p_type = u32::from_le_bytes(ph_entry[0..4].try_into().unwrap());
            if p_type == 3 {
                // PT_INTERP
                let p_offset = u64::from_le_bytes(ph_entry[8..16].try_into().unwrap()) as usize;
                let p_filesz = u64::from_le_bytes(ph_entry[32..40].try_into().unwrap()) as usize;
                let end = (p_offset + p_filesz).min(elf_data.len());
                let interp_bytes = &elf_data[p_offset..end];
                let len = interp_bytes.iter().position(|&b| b == 0).unwrap_or(interp_bytes.len());
                if len > 0 {
                    return core::str::from_utf8(&interp_bytes[..len]).ok().map(|s| s.to_string());
                }
            }
        }
        None
    }
    /// Only support processes with a single thread.
    pub fn exec(
        self: &Arc<Self>,
        elf_data: &[u8],
        args: Vec<String>,
        envs: Vec<String>,
        path: String,
        interp_mem_cache: Option<Arc<InterpMemCache>>,
        exe_mem_cache: Option<Arc<ElfMemCache>>
    ) {
        trace!("kernel: exec");
        info!("[exec-stage] begin path={} image_size={}", path, elf_data.len());
        // 多线程进程 exec：杀掉其他线程，只保留调用者（Linux 语义）
        let sibling_tasks = {
            let cur_local_tid = current_task()
                .unwrap()
                .inner_exclusive_access()
                .res.as_ref()
                .map(|r| r.tid)
                .unwrap_or(0);
            let mut inner = self.inner_exclusive_access();
            if inner.tasks.len() > 1 {
                if cur_local_tid != 0 {
                    inner.tasks.swap(0, cur_local_tid);
                }
                let sibling_tasks = inner.tasks.split_off(1);
                if let Some(task) = &mut inner.tasks[0] {
                    task.inner_exclusive_access().res.as_mut().map(|r| r.tid = 0);
                }
                sibling_tasks
            } else {
                Vec::new()
            }
        };
        let sibling_count = sibling_tasks.len();
        for sibling in sibling_tasks {
            if let Some(sibling) = sibling {
                remove_inactive_task(Arc::clone(&sibling));
                exit_robust_list(&sibling);
                let addr = sibling.inner_exclusive_access().tid_clear_address;
                if let Some(addr) = addr {
                    let token = self.inner_exclusive_access().memory_set.token();
                    if !self
                        .inner_exclusive_access()
                        .memory_set
                        .translated_byte_buffer(addr as *const u8, 4, 1)
                        .is_empty()
                    {
                        *translated_refmut(token, addr as *mut i32) = 0;
                        futex_wake_clear_child_tid(token, addr);
                    }
                }
                let mut sibling_inner = sibling.inner_exclusive_access();
                sibling_inner.signals |= SignalFlags::SIGKILL;
                sibling_inner.task_status = TaskStatus::Blocked;
                sibling_inner.needs_enqueue = false;
                sibling_inner.in_ready_queue = false;
                sibling_inner.tid_clear_address = None;
                sibling_inner.robust_list_head = 0;
                sibling_inner.robust_list_len = 0;
                *sibling_inner.futex_key.lock() = None;
                sibling_inner.exit_code = Some(-9);
            }
        }
        if sibling_count > 0 {
            let mut inner = self.inner_exclusive_access();
            inner.task_res_allocator = RecycleAllocator::new();
            let reserved_tid0 = inner.task_res_allocator.alloc();
            debug_assert_eq!(reserved_tid0, 0);
        }
        info!("[exec-stage] sibling threads cleared count={}", sibling_count);
        // memory_set with elf program headers/trampoline/trap context/user stack
        self.inner_exclusive_access().name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let (mut memory_set, mut ustack_base, mut entry_point, mut base_brk, tls_info, main_entry);
        if let Some(ref cache) = exe_mem_cache {
            // COW clone from cached MemorySet (skip frame_alloc + copy_data)
            trace!("kernel: exec .. COW from ElfMemCache");
            memory_set = MemorySet::new_bare();
            memory_set.map_trampoline();
            let (new_max_vpn, entry_adj, _base_adj) =
                memory_set.append_cow_from_cache(&cache.memory_set, 0, cache.max_end_vpn, cache.entry_point, cache.load_base);
            let max_end_va: VirtAddr = new_max_vpn.into();
            ustack_base = max_end_va.0 + USER_HEAP_SIZE + PAGE_SIZE;
            base_brk = max_end_va.0;
            entry_point = entry_adj;
            tls_info = cache.tls_info.clone();
            main_entry = entry_point;
            debug!(
                "[exec] COW-cloned from ElfMemCache, entry=0x{:x} base_brk=0x{:x}",
                entry_point, base_brk
            );
        } else {
            trace!("kernel: exec .. MemorySet::from_elf");
            info!("[exec-stage] building main ELF memory set");
            let (ms, usb, ep, bb, tls) = MemorySet::from_elf(elf_data);
            info!("[exec] from_elf: entry=0x{:x} base_brk=0x{:x} elf_size={}", ep, bb, elf_data.len());
            memory_set = ms;
            ustack_base = usb;
            entry_point = ep;
            base_brk = bb;
            tls_info = tls;
            main_entry = entry_point;
        };
        // 如果有解释器（动态链接），加载解释器的 LOAD 段并设置 AT_BASE
        let at_base = match interp_mem_cache {
            Some(ref cache) => {
                info!("[exec-stage] mapping interpreter cache");
                let load_bias = align_up(base_brk, cache.max_load_align);
                let (new_interp_max_vpn, interp_entry, interp_base) =
                    memory_set.append_cow_from_cache(&cache.memory_set, load_bias, cache.max_end_vpn, cache.entry_point, cache.load_base);
                let max_end_va: VirtAddr = new_interp_max_vpn.into();
                ustack_base = max_end_va.0 + USER_HEAP_SIZE + PAGE_SIZE;
                base_brk = max_end_va.0;
                entry_point = interp_entry;
                info!(
                    "[exec] COW-mapped cached interpreter, requested_base=0x{:x} aligned_load_bias=0x{:x} max_load_align=0x{:x} at_base=0x{:x}, interp_entry=0x{:x}, main_entry=0x{:x}",
                    base_brk, load_bias, cache.max_load_align, interp_base, interp_entry, main_entry
                );
                interp_base
            }
            None => {
                trace!("[exec] AT_BASE=0 (no interpreter loaded)");
                0
            }
        };
        // 调试：检查 VPN 0x165 的 PTE（用于排查 musl data segment 的 StorePageFault）
        let debug_vpn = VirtPageNum(0x165);
        if let Some(pte) = memory_set.translate(debug_vpn) {
            trace!("[exec] pid={} vpn=0x{:x} pte=0x{:x}", self.getpid(), debug_vpn.0, pte.bits);
        }
        // 分配 TLS+TCB 区域（glibc 依赖 TLS 来初始化 atexit/pointer_guard 等）
        let tp_value = if let Some(ref tls) = tls_info {
            let tls_page_count = (tls.memsz + PAGE_SIZE - 1) / PAGE_SIZE;
            let tcb_page_count = 2; // TCB + DTV + 额外空间
            let total_size = (tls_page_count + tcb_page_count) * PAGE_SIZE;
            // 在用户空间中找一个空闲区域放置 TLS（避免和栈/堆冲突）
            let tls_addr = memory_set.find_free_area(total_size);
            let tls_start = if tls_addr != 0 { tls_addr } else { base_brk };
            let tls_end = tls_start + total_size;
            // RISC-V TLS Variant I: tp 指向 TLS 数据末尾
            let tp_addr = tls_start + ((tls.memsz + tls.align.max(1) - 1) & !(tls.align.max(1) - 1));
            debug!("[exec] TLS: vaddr=0x{:x} filesz=0x{:x} memsz=0x{:x} align=0x{:x} area=[0x{:x}, 0x{:x}) tp=0x{:x} find_free=0x{:x}",
                tls.vaddr, tls.filesz, tls.memsz, tls.align, tls_start, tls_end, tp_addr, tls_addr);
            memory_set.insert_framed_area(
                VirtAddr::from(tls_start),
                VirtAddr::from(tls_end),
                MapPermission::R | MapPermission::W | MapPermission::U,
            );
            // 从 ELF 文件复制 TLS 初始模板到新 TLS 区域
            let tls_template = &elf_data[tls.offset..tls.offset + tls.filesz];
            let dst_bufs = memory_set.translated_byte_buffer(tls_start as *const u8, tls.filesz, 1);
            let mut copied = 0;
            for buf in dst_bufs {
                let len = buf.len();
                buf.copy_from_slice(&tls_template[copied..copied + len]);
                copied += len;
            }
            tp_addr
        } else {
            0
        };
        let new_token = memory_set.token();
        // substitute memory_set
        trace!("kernel: exec .. substitute memory_set");
        info!("[exec-stage] installing new address space");
        self.inner_exclusive_access().memory_set = memory_set;
        self.inner_exclusive_access().base_brk = base_brk;
        self.inner_exclusive_access().brk = base_brk;
        // exec 必须重置信号处理函数为 SIG_DFL，因为新地址空间中
        // 旧的 handler 地址已经无效（变成如 .dynstr 字符串等数据），
        // 保留它们会导致信号递送时跳转到非法地址执行（SIGILL）
        {
            let mut inner = self.inner_exclusive_access();
            inner.signals_action = [SigAction::default(); 64];
            inner.signals = SignalFlags::empty();
            inner.rt_pending = [0; super::signal::RT_PENDING_SLOTS];
            inner.sigpage_addr = 0;
        }
        // 关闭所有标记了 FD_CLOEXEC 的 fd（Linux exec 标准行为）
        // 避免 rustup 代理的 epoll/eventfd 等泄漏给真实 rustc
        {
            let mut inner = self.inner_exclusive_access();
            let len = inner.fd_table.len().min(inner.fd_flags.len());
            for i in 0..len {
                if inner.fd_flags[i] & 1 != 0 {
                    inner.fd_table[i] = None;
                    // 同步清理本进程的 epoll 状态（per-process）
                    inner.epoll_fds.remove(&i);
                    inner.epoll_regs.remove(&i);
                    for (_epfd, fds) in inner.epoll_regs.iter_mut() {
                        fds.remove(&i);
                    }
                }
            }
        }
        info!(
            "[exec] pid={} signals_action reset to SIG_DFL, pending signals cleared, entry_point=0x{:x}",
            self.getpid(), entry_point
        );
        // exec 不改变 cwd，cwd 是进程属性，在 Linux 标准行为中应保持不变
        // then we alloc user resource for main thread again
        // since memory_set has been changed
        trace!("kernel: exec .. alloc user resource for main thread again");
        info!("[exec-stage] allocating user stack and trap context");
        let task = self.inner_exclusive_access().get_task(0).unwrap();
        let mut task_inner = task.inner_exclusive_access();
        task_inner.signals = SignalFlags::empty();
        task_inner.signals_mask = SignalFlags::empty();
        task_inner.rt_pending = [0; super::signal::RT_PENDING_SLOTS];
        task_inner.saved_trap_cx_addrs = Vec::new();
        task_inner.tid_clear_address = None;
        task_inner.robust_list_head = 0;
        task_inner.robust_list_len = 0;
        *task_inner.futex_key.lock() = None;
        task_inner.res.as_mut().unwrap().ustack_base = ustack_base;
        task_inner.res.as_mut().unwrap().alloc_user_stack();
        task_inner.res.as_mut().unwrap().alloc_trap_cx();
        task_inner.trap_cx_ppn = task_inner.res.as_mut().unwrap().trap_cx_ppn();
        // push arguments on user stack
        trace!("kernel: exec .. push arguments on user stack");
        info!("[exec-stage] constructing initial user stack");
        let mut user_sp = task_inner.res.as_mut().unwrap().ustack_top();
        // 压入 4 个 usize 随机数
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 114;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 514;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 1919;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 810;
        let random_addr = user_sp;
        // 写入环境变量 PATH：工具链程序自动注入 toolchain 目录
        let needs_path = !envs.iter().any(|env| env.starts_with("PATH="));
        let needs_ld_path = !envs.iter().any(|env| env.starts_with("LD_LIBRARY_PATH="));
        let needs_ltproot = !envs.iter().any(|env| env.starts_with("LTPROOT="));
        #[cfg(target_arch = "riscv64")]
        let toolchain_bin = "/root/.rustup/toolchains/nightly-2026-05-28-riscv64gc-unknown-linux-gnu/bin";
        #[cfg(target_arch = "loongarch64")]
        let toolchain_bin = "/root/.rustup/toolchains/nightly-2026-05-28-loongarch64gc-unknown-linux-gnu/bin";
        #[cfg(feature = "board-nexys")]
        let default_path = "/usr/local/bin:/usr/bin:/bin:/";
        #[cfg(not(feature = "board-nexys"))]
        let default_path = "/usr/local/bin:/usr/bin:/bin";
        let path_str = if path.starts_with(toolchain_bin) {
            alloc::format!("PATH={}:{}", toolchain_bin, default_path)
        } else {
            alloc::format!("PATH={}", default_path)
        };
        user_sp -= path_str.len() + 1;
        user_sp -= user_sp % 16;
        let path_addr = user_sp;
        for (idx, c) in path_str.as_bytes().iter().enumerate() {
            *translated_refmut(new_token, (path_addr + idx) as *mut u8) = *c;
        }
        *translated_refmut(new_token, (path_addr + path_str.len()) as *mut u8) = 0;
        // 系统路径优先 → 系统二进制找到系统 libc（有 GLIBC_2.38）
        // /glibc/lib 兜底 → 比赛二进制找到比赛 libc
        #[cfg(target_arch = "riscv64")]
        let ld_path_str = "LD_LIBRARY_PATH=/usr/lib/riscv64-linux-gnu:/glibc/lib";
        #[cfg(target_arch = "loongarch64")]
        let ld_path_str = "LD_LIBRARY_PATH=/usr/lib/loongarch64-linux-gnu:/glibc/lib";
        user_sp -= ld_path_str.len() + 1;
        user_sp -= user_sp % 16;
        let ld_path_addr = user_sp;
        for (idx, c) in ld_path_str.as_bytes().iter().enumerate() {
            *translated_refmut(new_token, (ld_path_addr + idx) as *mut u8) = *c;
        }
        *translated_refmut(new_token, (ld_path_addr + ld_path_str.len()) as *mut u8) = 0;
        // 写入环境变量 LTPROOT=/glibc/ltp 或 /musl/ltp（float 测试需要）
        let ltp_root = if path.starts_with("/glibc/") { "/glibc/ltp" } else { "/musl/ltp" };
        let ltproot_str = alloc::format!("LTPROOT={}", ltp_root);
        user_sp -= ltproot_str.len() + 1;
        user_sp -= user_sp % 16;
        let ltproot_addr = user_sp;
        for (idx, c) in ltproot_str.as_bytes().iter().enumerate() {
            *translated_refmut(new_token, (ltproot_addr + idx) as *mut u8) = *c;
        }
        *translated_refmut(new_token, (ltproot_addr + ltproot_str.len()) as *mut u8) = 0;
        let mut env_data_addresses = Vec::new();
        for env in envs.iter() {
            user_sp -= env.len() + 1;
            user_sp -= user_sp % 16;
            let env_addr = user_sp;
            for (idx, byte) in env.as_bytes().iter().enumerate() {
                *translated_refmut(new_token, (env_addr + idx) as *mut u8) = *byte;
            }
            *translated_refmut(new_token, (env_addr + env.len()) as *mut u8) = 0;
            env_data_addresses.push(env_addr);
        }
        // 压入参数字符串
        let mut arg_data_addresses = Vec::new();
        for arg_str in args.iter() {
            user_sp -= arg_str.len() + 1;
            user_sp -= user_sp % 16;
            let p = user_sp;
            for (idx, c) in arg_str.as_bytes().iter().enumerate() {
                *translated_refmut(new_token, (p + idx) as *mut u8) = *c;
            }
            *translated_refmut(new_token, (p + arg_str.len()) as *mut u8) = 0;
            arg_data_addresses.push(p);
        }
        // 说是有 padding 但好像不用处理
        // let padding = user_sp % core::mem::size_of::<usize>();
        // for _ in 0..padding {
        //     user_sp -= 1;
        //     *translated_refmut(new_token, user_sp as *mut u8) = 0;
        // }
        // 写入 auxv
        let (elf_type, elf_entry_raw, phent, phnum, phdr_va_raw) = self.parse_elf_all_info(elf_data).unwrap();
        let main_load_bias = main_entry.saturating_sub(elf_entry_raw);
        let phdr_va = phdr_va_raw.saturating_add(main_load_bias);
        const AT_NULL: usize = 0;
        const AT_PHDR: usize = 3;
        const AT_PHENT: usize = 4;
        const AT_PHNUM: usize = 5;
        const AT_PAGESZ: usize = 6;
        const AT_BASE: usize = 7;
        const AT_ENTRY: usize = 9;
        const AT_HWCAP: usize = 16;
        const AT_RANDOM: usize = 25;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 0;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_NULL;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = main_entry;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_ENTRY;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = at_base;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_BASE;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = phnum; 
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_PHNUM;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = phent; 
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_PHENT;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = phdr_va; 
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_PHDR;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = random_addr;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_RANDOM;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = PAGE_SIZE;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_PAGESZ;
        #[cfg(target_arch = "riscv64")]
        const AT_HWCAP_VAL: usize = 0x112D; // I+M+A+F+D+C
        #[cfg(target_arch = "loongarch64")]
        const AT_HWCAP_VAL: usize = 0x4F; // CPUCFG|LAM|UAL|FPU|LSX|CRC32
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_HWCAP_VAL;
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = AT_HWCAP;
        info!("[exec] auxv: e_type={} raw_entry=0x{:x} main_bias=0x{:x} AT_PHDR=0x{:x} (raw=0x{:x}) AT_PHENT=0x{:x} AT_PHNUM={} AT_BASE=0x{:x} AT_ENTRY=0x{:x} AT_PAGESZ=0x{:x} AT_HWCAP=0x{:x} brk=0x{:x} tp=0x{:x} entry_point=0x{:x}",
            elf_type, elf_entry_raw, main_load_bias, phdr_va, phdr_va_raw, phent, phnum, at_base, main_entry, PAGE_SIZE, AT_HWCAP_VAL, self.inner_exclusive_access().brk, tp_value, entry_point);
        // Preserve execve envp, followed by kernel-provided compatibility defaults.
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 0;
        if needs_ltproot {
            user_sp -= core::mem::size_of::<usize>();
            *translated_refmut(new_token, user_sp as *mut usize) = ltproot_addr;
        }
        if needs_ld_path {
            user_sp -= core::mem::size_of::<usize>();
            *translated_refmut(new_token, user_sp as *mut usize) = ld_path_addr;
        }
        if needs_path {
            user_sp -= core::mem::size_of::<usize>();
            *translated_refmut(new_token, user_sp as *mut usize) = path_addr;
        }
        for &env_addr in env_data_addresses.iter().rev() {
            user_sp -= core::mem::size_of::<usize>();
            *translated_refmut(new_token, user_sp as *mut usize) = env_addr;
        }
        let env_base = user_sp;
        // 逆序写入各个 argv[i] 的指针
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = 0;
        for &arg_addr in arg_data_addresses.iter().rev() {
            user_sp -= core::mem::size_of::<usize>();
            *translated_refmut(new_token, user_sp as *mut usize) = arg_addr;
        }
        let argv_base = user_sp;
        // 写入参数个数
        user_sp -= core::mem::size_of::<usize>();
        *translated_refmut(new_token, user_sp as *mut usize) = args.len();
        #[cfg(target_arch = "riscv64")]
        {
            let hart_id = current_hart_id();
            let mut trap_cx = TrapContext::app_init_context(
                entry_point,
                user_sp,
                KERNEL_SPACE.lock().token(),
                task.kstack.get_top(),
                trap_handler as usize,
            );
            trap_cx.kernel_hartid = hart_id;
            trap_cx.x[11] = argv_base;
            trap_cx.x[12] = env_base;
            trap_cx.x[4] = tp_value;
            info!("[exec] sepc=0x{:x} sp=0x{:x} gp=0x{:x} tp=0x{:x} ra=0x{:x} a0=0x{:x} a1=0x{:x} a2=0x{:x}",
                trap_cx.sepc, trap_cx.x[2], trap_cx.x[3], trap_cx.x[4], trap_cx.x[1], trap_cx.x[10], trap_cx.x[11], trap_cx.x[12]);
            *task_inner.get_trap_cx() = trap_cx;
        }
        #[cfg(target_arch = "loongarch64")]
        {
            let mut trap_cx = TrapContext::app_init_context(
                entry_point,
                user_sp,
                0,
                task.kstack.get_top(),
                trap_handler as usize,
            );
            trap_cx.x[4] = args.len(); // a0 = argc
            trap_cx.x[5] = argv_base;  // a1 = argv
            trap_cx.x[6] = env_base;   // a2 = envp
            trap_cx.x[2] = tp_value;   // tp
            *task_inner.get_trap_cx() = trap_cx;
        }
        info!(
            "[exec-stage] ready to return to user entry=0x{:x} sp=0x{:x}",
            entry_point,
            user_sp
        );
    }

    /// Only support processes with a single thread.
    pub fn fork(self: &Arc<Self>, child_stack: usize, clone_flags: usize) -> (Arc<Self>, Arc<TaskControlBlock>) {
        trace!("kernel: fork");
        let parent_task = current_task().unwrap();
        let (parent_ustack_base, parent_trap_cx) = {
            let parent_task_inner = parent_task.inner_exclusive_access();
            let res = parent_task_inner.res.as_ref().unwrap();
            (res.ustack_base(), *parent_task_inner.get_trap_cx())
        };
        let mut parent = self.inner_exclusive_access();
        // assert_eq!(parent.thread_count(), 1);
        // CLONE_THREAD: 子进程继承父进程的 tgid（共享线程组）
        const CLONE_THREAD: usize = 0x00010000;
        let child_tgid = if clone_flags & CLONE_THREAD != 0 {
            parent.tgid
        } else {
            0 // 0 表示使用子进程自己的 pid
        };
        // 调试：检查父进程在 VPN 0x165 的 PTE（用于排查 StorePageFault）
        let debug_vpn = VirtPageNum(0x165);
        if let Some(pte) = parent.memory_set.translate(debug_vpn) {
            trace!("[fork] parent pid={} vpn=0x{:x} pte=0x{:x}", self.getpid(), debug_vpn.0, pte.bits);
        }
        // clone parent's memory_set completely including trampoline/ustacks/trap_cxs
        let memory_set = MemorySet::from_existed_user(&parent.memory_set);
        // alloc a pid
        let pid = pid_alloc();
        let pid_val = pid.0;
        // copy fd table
        let mut new_fd_table: Vec<Option<Arc<dyn File + Send + Sync>>> = Vec::new();
        for fd in parent.fd_table.iter() {
            if let Some(file) = fd {
                new_fd_table.push(Some(file.clone()));
            } else {
                new_fd_table.push(None);
            }
        }
        // create child process pcb
        let child = Arc::new(Self {
            pid,
            inner: SpinLock::new(ProcessControlBlockInner {
                is_zombie: false,
                memory_set,
                base_brk: parent.base_brk.clone(),
                brk: parent.brk.clone(),
                parent: Some(Arc::downgrade(self)),
                children: Vec::new(),
                exit_code: 0,
                group_exit_code: None,
                fd_table: new_fd_table,
                fd_flags: parent.fd_flags.clone(),
                epoll_fds: parent.epoll_fds.clone(),
                epoll_regs: parent.epoll_regs.clone(),
                signals: SignalFlags::empty(),
                signals_action: parent.signals_action,
                rt_pending: [0; super::signal::RT_PENDING_SLOTS],
                itimers: [(0, 0, 0, 0, 0); 3],
                tasks: Vec::new(),
                task_res_allocator: RecycleAllocator::new(),
                mutex_list: Vec::new(),
                semaphore_list: Vec::new(),
                condvar_list: Vec::new(),
                enable_deadlock_detect: false,
                need: Vec::new(),
                cred: parent.cred.clone(),
                pgid: parent.pgid,
                cwd: Arc::clone(&parent.cwd),
                root: Arc::clone(&parent.root),
                name: format!("Fork by {}", parent.name),
                exe_path: parent.exe_path.clone(),
                rlimits: parent.rlimits.clone(),
                utime: 0,
                stime: 0,
                cutime: 0,
                cstime: 0,
                change_time: parent.change_time,
                cmdline: parent.cmdline.clone(),
                sigpage_addr: 0,
                nice: 20,
                tgid: if child_tgid == 0 { pid_val } else { child_tgid },
                ioprio: 0,
                home_hart: select_hart(),
                forked_child: false,
            })
        });
        // add child
        parent.children.push(Arc::clone(&child));
        // create main thread of child process
        let task = Arc::new(TaskControlBlock::new(
            Arc::clone(&child),
            parent_ustack_base,
            // here we do not allocate trap_cx or ustack again
            // but mention that we allocate a new kstack here
            false,
            false,
        ));
        trace!("fork: Process {} fork a child process {} where its global tid is {}", current_process().getpid(), child.getpid(), task.tid);
        // attach task to child process
        let mut child_inner = child.inner_exclusive_access();
        child_inner.tasks.push(Some(Arc::clone(&task)));
        drop(child_inner);
        // modify kstack_top in trap_cx of this thread
        let task_inner = task.inner_exclusive_access();
        let trap_cx = task_inner.get_trap_cx();
        *trap_cx = parent_trap_cx;
        #[cfg(target_arch = "riscv64")]
        {
            trap_cx.kernel_sp = task.kstack.get_top();
        }
        #[cfg(target_arch = "loongarch64")]
        {
            trap_cx.kernel_sp = task.kstack.get_top() - 32;
        }
        #[cfg(target_arch = "riscv64")]
        if child_stack != 0 {
            trap_cx.set_sp(child_stack);
        }
        #[cfg(target_arch = "loongarch64")]
        if child_stack != 0 {
            trap_cx.set_sp(child_stack);
        }
        drop(task_inner);
        insert_into_pid2process(child.getpid(), Arc::clone(&child));
        (child, task)
    }

    /// Create(fork) a new thread to tasks
    /// 线程创建逻辑：在当前进程内创建一个新线程（TCB）
    /// 适配参数：child_stack(用户栈), clone_flags(标志), tls(线程本地存储), child_tid(用户态TID指针)
    pub fn clone_thread(self: &Arc<Self>, flags: usize, child_stack: usize, ptid: usize, tls: usize, child_tid: usize) -> isize {
        trace!("clone_thread: clone_thread inside process {}", self.getpid());
        let task = current_task().unwrap();
        let ustack_base = task.inner_exclusive_access().res.as_ref().unwrap().ustack_base;
        // 创建新线程的 TCB
        let new_task = Arc::new(TaskControlBlock::new(
            Arc::clone(self),
            ustack_base,
            if child_stack == 0 { true } else { false },
            true,
        ));
        let mut new_task_inner = new_task.inner_exclusive_access();
        let new_task_res = new_task_inner.res.as_ref().unwrap();
        let new_task_tid = new_task_res.tid;
        let new_task_global_tid = new_task.tid; // 把它作为 Linux 语义下的新线程 TID
        trace!("clone_thread: new thread global tid = {}", new_task_global_tid);
        let mut process_inner = self.inner_exclusive_access();
        let tasks = &mut process_inner.tasks;
        while tasks.len() < new_task_tid + 1 {
            tasks.push(None);
        }
        tasks[new_task_tid] = Some(Arc::clone(&new_task));
        let token = process_inner.memory_set.token(); // 拿到当前共享的页表 token
        drop(process_inner);
        let parent_trap_cx = task.inner_exclusive_access().get_trap_cx();
        let new_task_trap_cx = new_task_inner.get_trap_cx();
        *new_task_trap_cx = *parent_trap_cx;
        #[cfg(target_arch = "riscv64")]
        {
            new_task_trap_cx.x[10] = 0; // 子线程返回 0 (a0 = 0)
        }
        #[cfg(target_arch = "loongarch64")]
        {
            new_task_trap_cx.x[4] = 0; // 子线程返回 0 (a0 = 0)
        }
        new_task_trap_cx.kernel_sp = {
            #[cfg(target_arch = "riscv64")]
            { new_task.kstack.get_top() }
            #[cfg(target_arch = "loongarch64")]
            { new_task.kstack.get_top() - 32 }
        }; // 绑定新线程专属的内核栈
        if child_stack != 0 {
            #[cfg(target_arch = "riscv64")]
            {
                new_task_trap_cx.x[2] = child_stack;
            }
            #[cfg(target_arch = "loongarch64")]
            {
                new_task_trap_cx.x[3] = child_stack;
            }
        }
        const CLONE_SETTLS: usize = 0x00080000;
        const CLONE_PARENT_SETTID: usize = 0x00100000;
        const CLONE_CHILD_CLEARTID: usize = 0x00200000;
        const CLONE_CHILD_SETTID: usize = 0x01000000;
        if flags & CLONE_SETTLS != 0 {
            #[cfg(target_arch = "riscv64")]
            {
                new_task_trap_cx.x[4] = tls;
            }
            #[cfg(target_arch = "loongarch64")]
            {
                new_task_trap_cx.x[2] = tls;
            }
        }
        if flags & CLONE_PARENT_SETTID != 0 {
            *translated_refmut(token, ptid as *mut i32) = new_task_global_tid as i32;
        }
        if flags & CLONE_CHILD_SETTID != 0 && child_tid != 0 {
            new_task_inner.tid_clear_address = Some(child_tid);
            *translated_refmut(token, child_tid as *mut i32) = new_task_global_tid as i32;
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            new_task_inner.tid_clear_address = Some(child_tid);
        }
        drop(new_task_inner);
        add_task(Arc::clone(&new_task));
        new_task_global_tid as isize
    }

    /// Mmap（匿名）
    pub fn mmap(&self, mut start: usize, len: usize, permission: MapPermission, map_fixed: bool, shared: bool) -> (usize, isize) {
        let mut inner = self.inner_exclusive_access();
        if start == 0 {
            start = inner.memory_set.find_free_area(len);
            trace!("mmap: find_free_area at 0x{:#x}", start);
            if start == 0 { return (0, -1); }
        }
        let start_va = VirtAddr::from(start);
        let end_va = VirtAddr::from(start + len);
        if map_fixed {
            // MAP_FIXED：先解除重叠区域映射，再建新映射
            inner.memory_set.remove_framed_area(start_va, end_va, false);
        } else if inner.memory_set.is_mapped(start_va, end_va) {
            return (0, -1);
        }
        if shared {
            inner.memory_set.insert_shared_area(start_va, end_va, permission);
        } else {
            // 这里打个补丁，暂时只对"比较大"的内存使用懒分配
            if len > 0x6000 {
                inner.memory_set.insert_lazy_framed_area(start_va, end_va, permission);
            }
            else {
                inner.memory_set.insert_framed_area(start_va, end_va, permission);
            }
        }
        (start, 0)
    }
    /// 文件 mmap：PRIVATE 懒挂 page cache；SHARED 立刻挂同一 cache 页
    pub fn mmap_file(
        &self,
        mut start: usize,
        len: usize,
        permission: MapPermission,
        map_fixed: bool,
        shared: bool,
        inode: alloc::sync::Arc<crate::fs::OSInode>,
        file_offset: usize,
    ) -> (usize, isize) {
        let mut inner = self.inner_exclusive_access();
        if start == 0 {
            start = inner.memory_set.find_free_area(len);
            trace!("mmap_file: find_free_area at 0x{:#x}", start);
            if start == 0 {
                return (0, -1);
            }
        }
        let start_va = VirtAddr::from(start);
        let end_va = VirtAddr::from(start + len);
        if map_fixed {
            inner.memory_set.remove_framed_area(start_va, end_va, false);
        } else if inner.memory_set.is_mapped(start_va, end_va) {
            return (0, -1);
        }
        if shared {
            if inner
                .memory_set
                .insert_file_shared_area(start_va, end_va, permission, inode, file_offset, len)
                .is_err()
            {
                return (0, -1);
            }
        } else {
            inner.memory_set.insert_file_private_area(
                start_va,
                end_va,
                permission,
                inode,
                file_offset,
                len,
            );
        }
        (start, 0)
    }
    /// Munmap
    pub fn munmap(&self, start: VirtAddr, end: VirtAddr, unmap_only: bool) -> isize {
        let mut inner = self.inner_exclusive_access();
        inner.memory_set.remove_framed_area(start, end, unmap_only)
    }
    /// Spawn
    pub fn spawn(self: &Arc<Self>, elf_data: &[u8]) -> Arc<Self> {
        let (memory_set, ustack_base, entry_point, base_brk, _tls_info) = MemorySet::from_elf(elf_data);
        let pid_handle = pid_alloc();
        let pid_val = pid_handle.0;
        let inner = self.inner.lock();
        let mut rlimits = [RLimit { rlim_cur: RLIM_INFINITY, rlim_max: RLIM_INFINITY }; 16];
        rlimits[RLIMIT_STACK] = RLimit { rlim_cur: 8 * 1024 * 1024, rlim_max: 8 * 1024 * 1024 };
        rlimits[RLIMIT_NOFILE] = RLimit { rlim_cur: 256, rlim_max: 4096 };
        rlimits[RLIMIT_SIGPENDING] = RLimit { rlim_cur: 31823, rlim_max: 31823 };
        let process = Arc::new(ProcessControlBlock {
            pid: pid_handle,
            inner: SpinLock::new(ProcessControlBlockInner {
                is_zombie: false,
                memory_set,
                base_brk: base_brk,
                brk: base_brk,
                parent: Some(Arc::downgrade(self)),
                children: Vec::new(),
                exit_code: 0,
                group_exit_code: None,
                fd_table: vec![
                    // 0 -> stdin
                    Some(Arc::new(Stdin)),
                    // 1 -> stdout
                    Some(Arc::new(Stdout)),
                    // 2 -> stderr
                    Some(Arc::new(Stdout)),
                ],
                fd_flags: vec![0, 0, 0],
                epoll_fds: BTreeSet::new(),
                epoll_regs: BTreeMap::new(),
                signals: SignalFlags::empty(),
                signals_action: [SigAction::default(); 64],
                rt_pending: [0; super::signal::RT_PENDING_SLOTS],
                itimers: [(0, 0, 0, 0, 0); 3],
                tasks: Vec::new(),
                task_res_allocator: RecycleAllocator::new(),
                mutex_list: Vec::new(),
                semaphore_list: Vec::new(),
                condvar_list: Vec::new(),
                enable_deadlock_detect: false,
                need: Vec::new(),
                cred: inner.cred.clone(),
                pgid: inner.pgid,
                cwd: Arc::clone(&inner.cwd),
                root: Arc::clone(&inner.root),
                name: format!("Spawn by {}", inner.name),
                exe_path: String::new(),
                rlimits: rlimits,
                utime: 0,
                stime: 0,
                cutime: 0,
                cstime: 0,
                change_time: inner.change_time,
                cmdline: inner.cmdline.clone(),
                sigpage_addr: 0,
                nice: 20,
                tgid: pid_val,
                ioprio: 0,
                home_hart: select_hart(),
                forked_child: false,
            }),
        });
        let task = Arc::new(TaskControlBlock::new(
            Arc::clone(&process),
            ustack_base,
            true,
            true,
        ));
        let mut task_inner = task.inner_exclusive_access();
        let trap_cx = task_inner.get_trap_cx();
        let ustack_top = task_inner.res.as_ref().unwrap().ustack_top();
        let kstack_top = task.kstack.get_top();
        task_inner.stride = 0;
        task_inner.pass = 1;
        #[cfg(target_arch = "riscv64")]
        {
            *trap_cx = TrapContext::app_init_context(
                entry_point,
                ustack_top,
                KERNEL_SPACE.lock().token(),
                kstack_top,
                trap_handler as usize,
            );
        }
        #[cfg(target_arch = "loongarch64")]
        {
            *trap_cx = TrapContext::app_init_context(
                entry_point,
                ustack_top,
                0,
                kstack_top,
                trap_handler as usize,
            );
        }
        drop(task_inner);

        let mut process_inner = process.inner_exclusive_access();
        process_inner.tasks.push(Some(Arc::clone(&task)));
        drop(process_inner);
        
        insert_into_pid2process(process.getpid(), Arc::clone(&process));
        add_task(task);
        process
    }
    /// update available
    fn update_available(&self, inner: &ProcessControlBlockInner) -> Vec<usize> {
        let mut available = Vec::new();
        for mutex_opt in inner.mutex_list.iter() {
            if let Some(mutex) = mutex_opt {
                if mutex.is_locked() {
                    available.push(0);
                } else {
                    available.push(1);
                }
            }
        }
        for sem_opt in inner.semaphore_list.iter() {
            if let Some(sem) = sem_opt {
                let count = sem.get_count() as isize;
                if count < 0 {
                    available.push(0);
                } else {
                    available.push(count as usize);
                }
            }
        }
        available
    }
    /// update allocation
    fn update_allocation(&self, inner: &ProcessControlBlockInner) -> Vec<Vec<usize>> {
        let mut allocation = Vec::new();
        for _ in 0..inner.tasks.len() {
            allocation.push(vec![0; inner.mutex_list.len() + inner.semaphore_list.len()]);
        }
        let mut cnt = 0;
        for mutex_opt in inner.mutex_list.iter() {
            if let Some(mutex) = mutex_opt {
                match mutex.get_owner() {
                    Some(tid) => allocation[tid][cnt] = 1,
                    None => {}
                }
            }
            cnt += 1;
        }
        for sem_opt in inner.semaphore_list.iter() {
            if let Some(sem) = sem_opt {
                for (tid, times) in sem.inner.lock().allocations.iter() {
                    allocation[*tid][cnt] = *times;
                }
            }
            cnt += 1;
        }
        allocation
    }
    /// as its name told
    pub fn check_deadlock(&self, inner: &ProcessControlBlockInner, tid: usize, res_id: usize) -> bool {
        let n = inner.tasks.len();
        let m = inner.mutex_list.len() + inner.semaphore_list.len();
        let mut work = self.update_available(inner);
        let allocation = self.update_allocation(inner);
        let mut finish = vec![false; n];
        if res_id < inner.mutex_list.len() {
            if inner.mutex_list[res_id].as_ref().unwrap().is_locked() && inner.mutex_list[res_id].as_ref().unwrap().get_owner() == Some(tid) {
                return true;
            }
        }
        loop {
            let mut found = false;
            for i in 0..n {
                if !finish[i] {
                    let mut can_finish = true;
                    for j in 0..m {
                        if inner.need[i][j] > work[j] {
                            can_finish = false;
                            break;
                        }
                    }
                    if can_finish {
                        for j in 0..m {
                            work[j] += allocation[i][j];
                        }
                        finish[i] = true;
                        found = true;
                    }
                }
            }
            if !found {
                break;
            }
        }
        for i in 0..n {
            if !finish[i] {
                return true;
            }
        }
        false
    }
    /// get pid
    pub fn getpid(&self) -> usize {
        self.pid.0
    }
    /// change brk
    pub fn change_brk(&self, new_brk: usize) -> isize {
        let mut inner = self.inner_exclusive_access();
        let old_brk = inner.brk;
        let base_brk = inner.base_brk;
        if new_brk == 0 {
            trace!("change_brk: old_brk is 0x{:#x}", old_brk);
            return old_brk as isize;
        }
        if new_brk < base_brk {
            return -1;
        }
        // 堆不能涨出 ELF 末尾预留给 brk 的区间，避免顶到栈
        let heap_limit = base_brk.saturating_add(USER_HEAP_SIZE);
        if new_brk > heap_limit {
            error!(
                "[change_brk] reject: new_brk=0x{:x} > base_brk+USER_HEAP_SIZE=0x{:x}",
                new_brk, heap_limit
            );
            return -(crate::syscall::errno::ENOMEM);
        }
        let old_brk_vpn = VirtAddr::from(old_brk).ceil();
        let new_brk_vpn = VirtAddr::from(new_brk).ceil();
        if new_brk_vpn > old_brk_vpn {
            if inner
                .memory_set
                .append_to(VirtAddr::from(base_brk), VirtAddr::from(new_brk))
                .is_err()
            {
                return -(crate::syscall::errno::ENOMEM);
            }
            inner.brk = new_brk;
            new_brk as isize
        } else {
            inner
                .memory_set
                .shrink_to(VirtAddr::from(base_brk), VirtAddr::from(new_brk));
            inner.brk = new_brk;
            new_brk as isize
        }
    }
}
