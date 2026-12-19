//! Implementation of process [`ProcessControlBlock`] and task(thread) [`TaskControlBlock`] management mechanism
//!
//! Here is the entry for task scheduling required by other modules
//! (such as syscall or clock interrupt).
//! By suspending or exiting the current task, you can
//! modify task state and manage per-hart run queues in task/manager.rs,
//! and switch the control flow through PROCESSOR (in task/processor.rs) .
//!
//! Be careful when you see [`__switch`]. Control flow around this function
//! might not be what you expect.

mod context;
#[allow(dead_code)]
mod cred;
mod id;
mod manager;
mod process;
mod processor;
mod signal;
mod switch;
#[allow(clippy::module_inception)]
mod task;

use crate::drivers::block::ext4_flush_and_umount;
use crate::fs::{File, KernelLogBuffer, OSFile, OpenFlags, cleanup_msg_queues, dcache, open_file, resolve_user_path};
use crate::task::{id::TaskUserRes, manager::add_stopping_task};
use crate::timer::{FUTEX_QUEUE, remove_timer};
use crate::board::QEMUExit;
use crate::mm::{FrameTracker, MapPermission, MemorySet, PageTable, VirtAddr, VirtPageNum, frame_alloc, translated_refmut, flush_all};
use crate::config::{LOG_BUFFER_SIZE, PAGE_SIZE};
use crate::sync::SpinLock;
use crate::timer::get_time;
use crate::syscall::errno::*;
#[cfg(target_arch = "loongarch64")]
use crate::trap::{clear_ext_owner_if, sync_owned_user_ext_state};
use spin::Mutex;
use alloc::{sync::Arc, vec::Vec, collections::btree_map::BTreeMap, string::{String, ToString}};
use lazy_static::*;
use manager::fetch_task;
use switch::__switch;

/// 文件扩展大小限制
pub const RLIMIT_FSIZE: usize = 1;
/// 栈的长度
pub const RLIMIT_STACK: usize = 3;
/// 进程能够打开的最多文件数目
pub const RLIMIT_NOFILE: usize = 7;
/// 进程能够支持的最大排队实时信号(32-64)数目
pub const RLIMIT_SIGPENDING: usize = 11;
/// 最大值
pub const RLIM_INFINITY: u64 = !0;
const MAX_SHM_SEGMENTS: usize = 128;

/// Scheduling parameters for a task or process
#[repr(C, align(16))]
#[derive(Debug)]
pub struct SchedParam {
    /// scheduling priority
    pub sched_priority: i32,
}

/// shmid_ds 结构体（匹配 musl RISC-V 64-bit 布局）
#[repr(C)]
pub struct ShmIdDs {
    // ipc_perm (48 bytes)
    /// offset 0
    pub perm_key: i32,
    /// offset 4
    pub perm_uid: u32,
    /// offset 8
    pub perm_gid: u32,
    /// offset 12
    pub perm_cuid: u32,
    /// offset 16
    pub perm_cgid: u32,
    /// offset 20
    pub perm_mode: u32,
    /// offset 24
    pub perm_seq: u16,
    /// offset 26
    pub perm_pad1: u16,
    /// offset 32
    pub perm_unused1: u64,
    /// offset 40
    pub perm_unused2: u64,
    // shmid_ds
    /// offset 48
    pub shm_segsz: u64,
    /// offset 56
    pub shm_atime: i64,
    /// offset 64
    pub shm_dtime: i64,
    /// offset 72
    pub shm_ctime: i64,
    /// offset 80
    pub shm_cpid: i32,
    /// offset 84
    pub shm_lpid: i32,
    /// offset 88
    pub shm_nattch: u64,
    /// offset 96
    pub unused0: u64,
    /// offset 104
    pub unused1: u64,
}

/// clone_args structure for clone3 syscall ，这就是个简化版实现，为了兼容快速通过龙芯测试
#[repr(C)]
pub struct CloneArgs {
    /// flags
    pub flags: u64,
    /// pidfd
    pub pidfd: u64,
    /// child_tid
    pub child_tid: u64,
    /// parent_tid
    pub parent_tid: u64,
    /// exit_signal
    pub exit_signal: u64,
    /// stack
    pub stack: u64,
    /// stack_size
    pub stack_size: u64,
    /// tls
    pub tls: u64,
}

/// 共享内存段
pub struct ShmSegment {
    /// 主键
    pub id: usize,
    /// key
    pub key: usize,
    /// size
    pub size: usize,
    /// 申请物理页帧
    pub frames: Vec<Arc<FrameTracker>>,
    /// 附加进程数
    pub nattch: usize,
    /// 最近一次 attach 的地址，shmdt 用于查找对应段
    pub attach_addr: usize,
    /// cuid
    pub cuid: u32,
    /// cgid
    pub cgid: u32,
    /// uid
    pub uid: u32,
    /// gid
    pub gid: u32,
    /// cpid
    pub cpid: usize,
    /// lpid
    pub lpid: usize,
    /// mod
    pub mode: u16,
    /// 删除了
    pub deleted: bool,
    /// attach time
    pub atime: i64,
    /// dtime
    pub dtime: i64,
    /// change time
    pub ctime: i64,
}

/// 共享内存管理器
pub struct ShmManager {
    /// 段s
    pub segments: Vec<Option<ShmSegment>>,
    /// 用于分配下一个 id
    pub next_id: usize,
}

impl ShmManager {
    /// new 一个共享内存段
    pub fn new() -> Self {
        let mut segments = Vec::with_capacity(MAX_SHM_SEGMENTS);
        for _ in 0..MAX_SHM_SEGMENTS {
            segments.push(None);
        }
        Self {
            segments,
            next_id: 0,
        }
    }
    /// find by key
    pub fn find_by_key(&self, key: usize) -> Option<usize> {
        for (i, seg) in self.segments.iter().enumerate() {
            if let Some(ref seg) = seg {
                if seg.key == key && !seg.deleted {
                    return Some(i);
                }
            }
        }
        None
    }
    /// find by id
    pub fn find_by_id(&self, shmid: usize) -> Option<usize> {
        for (i, seg) in self.segments.iter().enumerate() {
            if let Some(ref seg) = seg {
                if seg.id == shmid && !seg.deleted {
                    return Some(i);
                }
            }
        }
        None
    }
    /// create a shm
    pub fn create(&mut self, key: usize, size: usize, shmflg: u32) -> isize {
        // 找一个空闲 slot
        let idx = match self.segments.iter().position(|s| s.is_none()) {
            Some(i) => i,
            None => return -ENOSPC,
        };
        // 分配物理帧（按 PAGE_SIZE 向上取整）
        let page_count = (size + PAGE_SIZE - 1) / PAGE_SIZE;
        let mut frames = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            match frame_alloc() {
                Some(f) => frames.push(Arc::new(f)),
                None => {
                    // 分配失败，之前已分配的帧会在 drop 时由 Arc<FrameTracker> 回收
                    return -ENOMEM;
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let process = current_process();
        let inner = process.inner_exclusive_access();
        let uid = inner.cred.euid;
        let gid = inner.cred.egid;
        let pid = process.getpid();
        let mode = (shmflg & 0o777) as u16;
        drop(inner);
        let now = get_time() as i64;
        self.segments[idx] = Some(ShmSegment {
            id,
            key,
            size,
            frames,
            nattch: 0,
            attach_addr: 0,
            cuid: uid,
            cgid: gid,
            uid,
            gid,
            cpid: pid,
            lpid: 0,
            mode,
            deleted: false,
            atime: 0,
            dtime: 0,
            ctime: now,
        });
        id as isize
    }
}

/// 闲置进程
pub const IDLEPROC_ELF: &[u8] = include_bytes!("../idleproc");

/// 决赛初始进程
#[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
pub const INITPROC_ELF: &[u8] = include_bytes!("../initproc");

/// 初赛初始进程
#[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
pub const INITPROC_CHU_ELF: &[u8] = include_bytes!("../initproc-chu");

/// Nexys A7 嵌入式验证初始进程（不依赖外置 SD/VirtIO ext4 即可运行基础内核检查）
#[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
pub const INITPROC_NEXYS_ELF: &[u8] = include_bytes!("../initproc-nexys");

fn selected_initproc_elf() -> &'static [u8] {
    #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
    {
        INITPROC_NEXYS_ELF
    }
    #[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
    if crate::mm::use_preliminary_initproc() {
        INITPROC_CHU_ELF
    } else {
        INITPROC_ELF
    }
}

/// Cached interpreter memory areas (bias=0) for COW re-mapping on exec.
/// Cached pre-parsed ELF memory layout (bias=0), shared via COW on exec.
/// Used for both interpreters (ld.so) and executables (busybox).
pub struct ElfMemCache {
    /// MemorySet of the ELF loaded at bias=0.
    /// Keeps both the page table (physical frames alive) and permission info (W retained in map_perm).
    pub memory_set: MemorySet,
    /// Max end VPN at bias=0 (to avoid recomputing)
    pub max_end_vpn: VirtPageNum,
    /// Entry point of the ELF at bias=0
    pub entry_point: usize,
    /// Base address (first LOAD vaddr) at bias=0
    pub load_base: usize,
    /// Maximum PT_LOAD alignment requirement at bias=0
    pub max_load_align: usize,
    /// TLS info at bias=0 (None for most static executables)
    pub tls_info: Option<crate::mm::TlsInfo>,
}

#[repr(C)]
///
pub struct SigInfo {
    ///
    pub si_signo: i32,
    ///
    pub si_errno: i32,
    ///
    pub si_code: i32,
    ///
    pub _pad: [u8; 128 - 12], // Linux 规定 siginfo_t 总大小为 128 字节
}

#[repr(C)]
///
pub struct UserRegsStruct {
    ///
    pub pc: usize,  // 0
    ///
    pub ra: usize,  // 8
    ///
    pub sp: usize,  // 16
    ///
    pub gp: usize,  // 24
    ///
    pub tp: usize,  // 32
    ///
    pub t0: usize,  // 40
    ///
    pub t1: usize,  // 48
    ///
    pub t2: usize,  // 56
    ///
    pub s0: usize,  // 64
    ///
    pub s1: usize,  // 72
    ///
    pub a0: usize,  // 80
    ///
    pub a1: usize,  // 88
    ///
    pub a2: usize,  // 96
    ///
    pub a3: usize,  // 104
    ///
    pub a4: usize,  // 112
    ///
    pub a5: usize,  // 120
    ///
    pub a6: usize,  // 128
    ///
    pub a7: usize,  // 136 <- 刚好对应整个 UContext 偏移 0xb0 的地方
    ///
    pub s2: usize,
    ///
    pub s3: usize,
    ///
    pub s4: usize,
    ///
    pub s5: usize,
    ///
    pub s6: usize,
    ///
    pub s7: usize,
    ///
    pub s8: usize,
    ///
    pub s9: usize,
    ///
    pub s10: usize,
    ///
    pub s11: usize,
    ///
    pub t3: usize,
    ///
    pub t4: usize,
    ///
    pub t5: usize,
    ///
    pub t6: usize,
}

#[cfg(target_arch = "loongarch64")]
#[repr(C)]
/// LoongArch64 mcontext gregs — matches LA64 ABI register order (r1-r31 + pc)
pub struct LaUserRegs {
    /// era (return address)
    pub pc: usize,
    /// r1
    pub ra: usize,
    /// r2
    pub tp: usize,
    /// r3
    pub sp: usize,
    /// r4
    pub a0: usize,
    /// r5
    pub a1: usize,
    /// r6
    pub a2: usize,
    /// r7
    pub a3: usize,
    /// r8
    pub a4: usize,
    /// r9
    pub a5: usize,
    /// r10
    pub a6: usize,
    /// r11
    pub a7: usize,
    /// r12
    pub t0: usize,
    /// r13
    pub t1: usize,
    /// r14
    pub t2: usize,
    /// r15
    pub t3: usize,
    /// r16
    pub t4: usize,
    /// r17
    pub t5: usize,
    /// r18
    pub t6: usize,
    /// r19
    pub t7: usize,
    /// r20
    pub t8: usize,
    /// r21 (reserved / ua0)
    pub u0: usize,
    /// r22
    pub fp: usize,
    /// r23
    pub s0: usize,
    /// r24
    pub s1: usize,
    /// r25
    pub s2: usize,
    /// r26
    pub s3: usize,
    /// r27
    pub s4: usize,
    /// r28
    pub s5: usize,
    /// r29
    pub s6: usize,
    /// r30
    pub s7: usize,
    /// r31
    pub s8: usize,
}

#[cfg(target_arch = "riscv64")]
#[repr(C, align(16))]
///
pub struct MContext {
    ///
    pub gregs: UserRegsStruct,
    /// 32个浮点寄存器 + 1个 fcsr
    pub fpregs: [u64; 33],
}

#[cfg(target_arch = "loongarch64")]
#[repr(C)]
///
pub struct MContext {
    ///
    pub gregs: LaUserRegs,
    /// 32个浮点寄存器 + 1个 fcsr
    pub fpregs: [u64; 33],
    ///
    pub lsxregs: [[u64; 2]; 32],
}

#[repr(C)]
///
pub struct Sigset_t {
    ///
    pub signals: [u64; 1],
}

#[repr(C)]
///
pub struct Stack_t {
    /// 栈指针
    pub ss_sp: usize,
    /// 栈标志
    pub ss_flags: i32,
    /// 栈大小
    pub ss_size: usize,
}

#[repr(C)]
///
pub struct UContext {
    ///
    pub uc_flags: usize,
    ///
    pub uc_link: usize,
    ///
    pub uc_stack: Stack_t,
    /// 64 位信号掩码
    pub uc_sigmask: Sigset_t,
    /// paddings
    pub paddings: [u8; 1024 / 8 - core::mem::size_of::<Sigset_t>()],
    ///
    pub uc_mcontext: MContext,
}

#[repr(C)]
/// 整体压入用户栈的完整信号通信帧
pub struct SignalUserFrame {
    ///
    pub info: SigInfo,
    ///
    pub ucontext: UContext,
}

/// Add init process to the manager
pub fn add_initproc() {
    let ram_end = crate::mm::runtime_ram_upper_bound();
    #[cfg(all(target_arch = "riscv64", feature = "board-nexys"))]
    info!(
        "initproc: nexys bring-up, RAM end {:#x}, timer={} Hz",
        ram_end,
        crate::config::clock_freq()
    );
    #[cfg(not(all(target_arch = "riscv64", feature = "board-nexys")))]
    if crate::mm::use_preliminary_initproc() {
        info!(
            "initproc: preliminary (chu), RAM end {:#x} <= {:#x}",
            ram_end,
            crate::config::PRELIMINARY_INITPROC_RAM_END
        );
    } else {
        info!(
            "initproc: final, RAM end {:#x} > {:#x}",
            ram_end,
            crate::config::PRELIMINARY_INITPROC_RAM_END
        );
    }
    let _idleproc = IDLEPROC.clone();
    let _initproc = INITPROC.clone();
    let _klog = KLOG.lock();
}


/// process running time
pub struct PTime {
    /// utime
    pub utime: usize,
    /// stime
    pub stime: usize,
    /// cutime
    pub cutime: usize,
    /// cstime
    pub cstime: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
/// system information
pub struct UtsName {
    /// rCore
    pub sysname: [u8; 65],
    /// debian
    pub nodename: [u8; 65],
    /// 5.10.0 我瞎编的
    pub release: [u8; 65],
    /// v1 我瞎编的
    pub version: [u8; 65],
    /// riscv64
    pub machine: [u8; 65],
    /// (none)
    pub domainname: [u8; 65],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
/// SigAction
pub struct SigAction {
    /// 信号处理函数的虚拟地址
    pub handler: usize,
    /// 标志位
    pub flags: usize,
    /// 信号返回地址
    pub restorer: usize,
    /// 处理信号期间要屏蔽的信号掩码
    pub mask: u64,
}

impl SigAction {
    /// default
    pub fn default() -> SigAction {
        SigAction {
            handler: 0,
            flags: 0,
            restorer: 0,
            mask: 0
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
/// Resourec 分配限制
pub struct RLimit {
    /// 当前生效的限制
    pub rlim_cur: u64,
    /// 软限制能达到的最大上限
    pub rlim_max: u64,
}

/// 系统信息结构体
#[repr(C)]
pub struct SysInfo {
    /// 启动时间（秒）
    pub uptime: i64,
    /// 负载平均值（1, 5, 15 分钟）
    pub loads: [u64; 3],
    /// 总内存
    pub totalram: u64,
    /// 可用内存
    pub freeram: u64,
    /// 共享内存
    pub sharedram: u64,
    /// 缓冲区内存
    pub bufferram: u64,
    /// 总交换空间
    pub totalswap: u64,
    /// 可用交换空间
    pub freeswap: u64,
    /// 进程数
    pub procs: u16,
    /// 总高端内存
    pub totalhigh: u64,
    /// 可用高端内存
    pub freehigh: u64,
    /// 内存单元大小
    pub mem_unit: u32,
}

#[repr(C)]
/// 写回记账文件结构体
pub struct AcctRecord {
    /// 记账标志（例如是否执行过 fork 但没 exec 
    ac_flag: u8,
    /// 用户的 UID
    ac_uid: u16,
    /// 用户的 GID
    ac_gid: u16,
    /// 控制终端设备号
    ac_tty: u16,
    /// 进程创建时间（自 1970 纪元以来的秒数）
    ac_btime: u32,
    /// 用户态消耗的 CPU 时间 (clock ticks)
    ac_utime: u16,
    /// 内核态消耗的 CPU 时间
    ac_stime: u16,
    /// 进程总共生存的时间
    ac_etime: u16,
    /// 平均内存使用量
    ac_mem: u16,
    /// 传输的字符量
    ac_io: u16,
    /// 读写的数据块数
    ac_rw: u16,
    /// 次要页面错误数
    ac_minflt: u16,
    /// 主要页面错误数
    ac_majflt: u16,
    /// 交换分区的次数
    ac_swaps: u16,
    /// 进程退出码 (exit_code)
    ac_exitcode: u32,
    /// 触发此记录的命令名（通常是进程名，最多16字节）
    ac_comm: [u8; 17],
    /// 对齐垫片
    ac_pad: [u8; 10],
}

/// Backward-compat alias
pub type InterpMemCache = ElfMemCache;

lazy_static! {
    /// Creation of idle process
    pub static ref IDLEPROC: Arc<ProcessControlBlock> = {
        ProcessControlBlock::new(IDLEPROC_ELF)
    };
    /// Creation of initial process (初赛 or 决赛 ELF, chosen from FDT RAM end)
    pub static ref INITPROC: Arc<ProcessControlBlock> = {
        IDLEPROC.spawn(selected_initproc_elf())
    };
    /// Creation of logging buffer
    pub static ref KLOG: SpinLock<KernelLogBuffer> = {
        SpinLock::new(KernelLogBuffer {
            buffer: [0; LOG_BUFFER_SIZE],
            head: 0,
            tail: 0,
            total_written: 0,
        })
    };
    /// Creation of SHM_MANAGER
    pub static ref SHM_MANAGER: SpinLock<ShmManager> = {
        SpinLock::new(ShmManager::new())
    };
    /// ACCT FILE
    pub static ref ACCT_FILE: Mutex<Option<Arc<OSFile>>> = Mutex::new(None);
    /// Uts
    pub static ref GLOBAL_UTS: Mutex<UtsName> = Mutex::new(
        UtsName {
            sysname: {
                let mut arr = [0; 64 + 1];
                arr[0..5].copy_from_slice(b"Linux");
                arr
            },
            nodename: {
                let mut arr = [0; 64 + 1];
                arr[0..6].copy_from_slice(b"debian");
                arr
            },
            release: {
                let mut arr = [0; 64 + 1];
                arr[0..6].copy_from_slice(b"5.10.0");
                arr
            },
            version: {
                let mut arr = [0; 64 + 1];
                arr[0..31].copy_from_slice(b"#1 SMP Debian 5.10.0-11-riscv64");
                arr
            },
            machine: {
                let mut arr = [0; 64 + 1];
                #[cfg(target_arch = "riscv64")]
                arr[0..7].copy_from_slice(b"riscv64");
                #[cfg(target_arch = "loongarch64")]
                arr[0..11].copy_from_slice(b"loongarch64");
                arr
            },
            domainname: {
                let mut arr = [0; 64 + 1];
                arr[0..6].copy_from_slice(b"(none)");
                arr
            },
        }
    );
    // /// Ltp interprep libc.so.6
    // pub static ref MMAP_CACHE: Mutex<BTreeMap<(String, usize, usize), Arc<[u8]>>> = Mutex::new(BTreeMap::new());
    /// Memory cache: stores bias=0 MemorySet for COW re-mapping on exec.
    /// Used for both interpreters and executables.
    pub static ref ELF_MEM_CACHE: Mutex<BTreeMap<String, Arc<ElfMemCache>>> = Mutex::new(BTreeMap::new());
    /// Interpreters only — separate cache to avoid polluting the exe cache.
    pub static ref INTERP_MEM_CACHE: Mutex<BTreeMap<String, Arc<ElfMemCache>>> = Mutex::new(BTreeMap::new());
}

/// Shared internals: resolve and parse ELF, store in `cache_map`.
fn resolve_elf_cache_inner(
    cache_map: &Mutex<BTreeMap<String, Arc<ElfMemCache>>>,
    path: Option<&str>,
) -> Option<Arc<ElfMemCache>> {
    fn parse_max_load_align(elf_bytes: &[u8]) -> usize {
        let elf = match xmas_elf::ElfFile::new(elf_bytes) {
            Ok(elf) => elf,
            Err(_) => return PAGE_SIZE,
        };
        let mut max_align = PAGE_SIZE;
        for i in 0..elf.header.pt2.ph_count() {
            let Ok(ph) = elf.program_header(i) else { continue };
            let Ok(ph_type) = ph.get_type() else { continue };
            if ph_type == xmas_elf::program::Type::Load {
                max_align = max_align.max(ph.align() as usize).max(PAGE_SIZE);
            }
        }
        max_align
    }
    let p = path?;
    // 1. Check cache
    {
        let cache = cache_map.lock();
        if let Some(entry) = cache.get(p) {
            debug!("[exec] ELF cache hit: {}", p);
            return Some(entry.clone());
        }
    }
    // 2. Open and read into buddy frames
    let file = match resolve_user_path(p, -100, dcache::LookupFlags::empty()) {
        Ok(dcache::LookupResult::Found(dentry)) => {
            match open_file(dentry, OpenFlags::RDONLY.bits()) {
                Ok(f) => f,
                Err(e) => {
                    debug!("[exec] resolve_elf_cache: failed to open {}: {}", p, e);
                    return None;
                }
            }
        }
        Ok(dcache::LookupResult::Notfound(..)) => {
            debug!("[exec] resolve_elf_cache: {} not found", p);
            return None;
        }
        Err(e) => {
            debug!("[exec] resolve_elf_cache: failed to resolve {}: {}", p, e);
            return None;
        }
    };
    let image = file.read_all()?;
    if image.len() < 4 || image[0..4] != [0x7f, 0x45, 0x4c, 0x46] {
        error!("[exec] resolve_elf_cache: {} is not a valid ELF", p);
        return None;
    }
    info!("[exec] resolve_elf_cache: LOADED {}", p);
    // 3. Parse and cache
    let mut temp_ms = MemorySet::new_bare();
    let (max_end_vpn_at_0, entry_point_at_0, load_base_at_0, tls_at_0) =
        temp_ms.load_elf_segments_bias(image.as_bytes(), 0);
    let max_load_align = parse_max_load_align(image.as_bytes());
    let cache_entry = Arc::new(ElfMemCache {
        memory_set: temp_ms,
        max_end_vpn: max_end_vpn_at_0,
        entry_point: entry_point_at_0,
        load_base: load_base_at_0,
        max_load_align,
        tls_info: tls_at_0,
    });
    {
        let mut c = cache_map.lock();
        if !c.contains_key(p) {
            c.insert(p.to_string(), cache_entry.clone());
            debug!("[exec] resolve_elf_cache: cached {}", p);
        }
    }
    Some(cache_entry)
}

/// Resolve interpreter: try each candidate path against INTERP_MEM_CACHE.
pub fn resolve_interp_cache(candidates: &[String]) -> Option<(Arc<ElfMemCache>, String)> {
    for p in candidates {
        if let Some(cache) = resolve_elf_cache_inner(&INTERP_MEM_CACHE, Some(p)) {
            return Some((cache, p.clone()));
        }
    }
    None
}

/// Resolve executable cache: check ELF_MEM_CACHE for a single path.
pub fn resolve_elf_cache(path: Option<&str>) -> Option<Arc<ElfMemCache>> {
    resolve_elf_cache_inner(&ELF_MEM_CACHE, path)
}

/// Make current task suspended and switch to the next task
pub fn suspend_current_and_run_next() {
    // There must be an application running.
    let task = take_current_task().unwrap();

    // ---- access current TCB exclusively
    let mut task_inner = task.inner_exclusive_access();
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    // Change status to Ready
    task_inner.task_status = TaskStatus::Ready;
    task_inner.needs_enqueue = true;
    drop(task_inner);
    // ---- release current TCB

    processor::defer_current_task_release(task);
    // jump to scheduling cycle
    schedule(task_cx_ptr);
}

/// Make current task blocked and switch to the next task.
pub fn block_current_and_run_next() {
    let task = take_current_task().unwrap();
    let mut task_inner = task.inner_exclusive_access();
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    task_inner.task_status = TaskStatus::Blocked;
    task_inner.needs_enqueue = false;
    drop(task_inner);
    processor::defer_current_task_release(task);
    schedule(task_cx_ptr);
}

/// Block the current task only if it is still pending sleep.
pub fn block_current_and_run_next_if_blocking() {
    let task = take_current_task().unwrap();
    let mut task_inner = task.inner_exclusive_access();
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    match task_inner.task_status {
        TaskStatus::Blocking => {
            task_inner.task_status = TaskStatus::Blocked;
            task_inner.needs_enqueue = false;
            drop(task_inner);
            processor::defer_current_task_release(task);
            schedule(task_cx_ptr);
        }
        TaskStatus::Ready => {
            task_inner.task_status = TaskStatus::Running;
            task_inner.needs_enqueue = false;
            drop(task_inner);
            processor::restore_current_task(task);
        }
        _ => {
            drop(task_inner);
            processor::restore_current_task(task);
        }
    }
}

/// Exit the current 'Running' task and run the next task in task list.
pub fn exit_current_and_run_next(exit_code: i32) {
    let exit_proc = current_task().unwrap().process.upgrade().unwrap();
    let exit_pid = exit_proc.getpid();
    trace!(
        "kernel: pid[{}] tgid[{}] exit_current_and_run_next",
        exit_pid,
        current_task().unwrap().tid,
    );
    info!("[exit] pid={} name={} exit_code={}", exit_pid, exit_proc.inner_exclusive_access().name, exit_code);
    // take from Processor
    let task = take_current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    exit_robust_list(&task);
    let addr = task.inner_exclusive_access().tid_clear_address;
    if let Some(addr) = addr {
        let token = process.inner_exclusive_access().memory_set.token();
        if !process.inner_exclusive_access().memory_set.translated_byte_buffer(addr as *const u8, 4, 1).is_empty() {
            *translated_refmut(token, addr as *mut i32) = 0;
            futex_wake_clear_child_tid(token, addr);
        }
    }
    let mut task_inner = task.inner_exclusive_access();
    let tid = task_inner.res.as_ref().unwrap().tid;
    // record exit code
    task_inner.exit_code = Some(exit_code);
    // Non-main threads stay in process_inner.tasks until waittid() reaps them.
    // Keep TaskUserRes alive as well, otherwise local tid / trap_cx / user stack
    // are released too early and a later clone_thread() may remap the same slot.
    if tid == 0 {
        task_inner.res = None;
    }
    // here we do not remove the thread since we are still using the kstack
    // it will be deallocated when sys_waittid is called
    drop(task_inner);

    // Move the task to stop-wait status, to avoid kernel stack from being freed
    if tid == 0 {
        processor::defer_current_task_release(task.clone());
        add_stopping_task(task);
    } else {
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.needs_enqueue = false;
        }
        processor::defer_current_task_release(task.clone());
        drop(task);
    }
    // however, if this is the main thread of current process
    // the process should terminate at once
    if tid == 0 {
        let pid = process.getpid();
        let before_cleanup = crate::mm::frame_available();
        record_exit(exit_code as u32, &process.inner_exclusive_access().name);
        trace!("[exit] pid={} cleanup step1: record_exit done", pid);
        // 清理该进程创建的 IPC 资源（消息队列等）
        cleanup_msg_queues(pid);
        trace!("[exit] pid={} cleanup step2: cleanup_msg_queues done", pid);
        if pid == INIT_PID {
            // Persist FS state before QEMU tears down the virtio disk.
            ext4_flush_and_umount();
            if exit_code != 0 {
                //crate::sbi::shutdown(255); //255 == -1 for err hint
                crate::board::QEMU_EXIT_HANDLE.exit_failure();
            } else {
                //crate::sbi::shutdown(0); //0 for success hint
                crate::board::QEMU_EXIT_HANDLE.exit_success();
            }
        }
        remove_from_pid2process(pid);
        trace!("[exit] pid={} cleanup step3: remove_from_pid2process done", pid);
        let mut process_inner = process.inner_exclusive_access();
        // mark this process as a zombie process
        process_inner.is_zombie = true;
        // record exit code of main process
        process_inner.exit_code = exit_code;
        // 向父进程发送 SIGCHLD（Busybox wait 依赖此信号）
        if let Some(parent) = process_inner.parent.as_ref().and_then(|p| p.upgrade()) {
            let parent_pid = parent.getpid();
            let mut parent_inner = parent.inner_exclusive_access();
            parent_inner.enqueue_signal(SignalFlags::SIGCHLD);
            drop(parent_inner);
            wakeup_parent_main(&parent);
            info!("[exit] pid={} zombie=true, SIGCHLD → parent pid={}", pid, parent_pid);
        } else {
            info!("[exit] pid={} zombie=true, no parent (orphan)", pid);
        }

        let adopted_children = if !Arc::ptr_eq(&process, &INITPROC) {
            trace!("[exit] pid={} cleanup step4: moving children to init", pid);
            core::mem::take(&mut process_inner.children)
        } else {
            Vec::new()
        };

        if !adopted_children.is_empty() {
            drop(process_inner);
            let mut initproc_inner = INITPROC.inner_exclusive_access();
            for child in adopted_children {
                child.inner_exclusive_access().parent = Some(Arc::downgrade(&INITPROC));
                initproc_inner.children.push(child);
            }
            trace!("[exit] pid={} cleanup step5: children moved, count={}", pid, initproc_inner.children.len());
            drop(initproc_inner);
            process_inner = process.inner_exclusive_access();
        }

        // deallocate user res (including tid/trap_cx/ustack) of all threads
        // it has to be done before we dealloc the whole memory_set
        // otherwise they will be deallocated twice
        let mut recycle_res = Vec::<TaskUserRes>::new();
        let token = process_inner.memory_set.token();
        let thread_tasks: Vec<_> = process_inner
            .tasks
            .iter()
            .filter_map(|t| t.as_ref().map(Arc::clone))
            .collect();
        drop(process_inner);
        trace!("[exit] pid={} cleanup step6: starting task cleanup, task_count={}", pid, thread_tasks.len());
        for task in thread_tasks {
            // if other tasks are Ready in TaskManager or waiting for a timer to be
            // expired, we should remove them.
            //
            // Mention that we do not need to consider Mutex/Semaphore since they
            // are limited in a single process. Therefore, the blocked tasks are
            // removed when the PCB is deallocated.
            trace!("kernel: exit_current_and_run_next .. remove_inactive_task");
            remove_inactive_task(Arc::clone(&task));
            #[cfg(target_arch = "loongarch64")]
            clear_ext_owner_if(&Arc::downgrade(&task));
            exit_robust_list(&task);
            let addr = task.inner_exclusive_access().tid_clear_address;
            if let Some(addr) = addr {
                if !process
                    .inner_exclusive_access()
                    .memory_set
                    .translated_byte_buffer(addr as *const u8, 4, 1)
                    .is_empty()
                {
                    *translated_refmut(token, addr as *mut i32) = 0;
                    futex_wake_clear_child_tid(token, addr);
                }
            }
            let mut task_inner = task.inner_exclusive_access();
            if let Some(res) = task_inner.res.take() {
                recycle_res.push(res);
            }
        }
        trace!("[exit] pid={} cleanup step7: tasks removed", pid);
        trace!("[exit] pid={} cleanup step8: dropping recycle_res (count={})", pid, recycle_res.len());
        recycle_res.clear();
        trace!("[exit] pid={} cleanup step9: recycle_res cleared", pid);

        let mut process_inner = process.inner_exclusive_access();
        process_inner.children.clear();
        // deallocate other data in user space i.e. program code/data section
        process_inner.memory_set.recycle_data_pages();
        trace!("[exit] pid={} cleanup step10: recycle_data_pages done", pid);
        flush_all();
        trace!("[exit] pid={} cleanup step11: flush_all done", pid);
        // drop file descriptors
        process_inner.fd_table.clear();
        // remove all tasks
        process_inner.tasks.clear();
        trace!("[exit] pid={} cleanup step12: fd_table & tasks cleared", pid);
        drop(process_inner);
        trace!("[exit] pid={} after cleanup: frame_available={}, freed={}", pid, crate::mm::frame_available(), crate::mm::frame_available().saturating_sub(before_cleanup));
    }
    info!("[exit] pid={} cleanup done, scheduling away", exit_pid);
    drop(process);
    // we do not have to save task context
    let mut _unused = TaskContext::zero_init();
    schedule(&mut _unused as *mut _);
}

/// Exit the current task and all other tasks in the same process (Linux exit_group).
///
/// Cleanup mirrors the main-thread path of `exit_current_and_run_next`, with proper
/// `take_current` / `defer_current_task_release` / `add_stopping_task` /
/// pre-schedule `drop(process)` so TCB/PCB Arcs are not abandoned on the dying kernel stack.
pub fn exit_group_current_and_run_next(exit_code: i32) {
    info!("[exit] pid={} name={} exit_code={}", current_process().getpid(), current_process().inner_exclusive_access().name, exit_code);
    // take from Processor — do not leave a clone while PROCESSOR.current still holds us
    let task = take_current_task().unwrap();
    let process = task.process.upgrade().unwrap();
    exit_robust_list(&task);
    let addr = task.inner_exclusive_access().tid_clear_address;
    if let Some(addr) = addr {
        let token = process.inner_exclusive_access().memory_set.token();
        if !process
            .inner_exclusive_access()
            .memory_set
            .translated_byte_buffer(addr as *const u8, 4, 1)
            .is_empty()
        {
            *translated_refmut(token, addr as *mut i32) = 0;
            futex_wake_clear_child_tid(token, addr);
        }
    }
    let mut task_inner = task.inner_exclusive_access();
    task_inner.exit_code = Some(exit_code);
    task_inner.res = None;
    drop(task_inner);

    // 与主线程 exit 对齐：切走后再松 CPU ownership；stop_task 保 kstack 不被过早回收
    processor::defer_current_task_release(task.clone());
    add_stopping_task(task);

    let pid = process.getpid();
    cleanup_msg_queues(pid);
    if pid == INIT_PID {
        // Persist FS state before QEMU tears down the virtio disk.
        ext4_flush_and_umount();
        if exit_code != 0 {
            crate::board::QEMU_EXIT_HANDLE.exit_failure();
        } else {
            crate::board::QEMU_EXIT_HANDLE.exit_success();
        }
    }
    remove_from_pid2process(pid);

    let mut process_inner = process.inner_exclusive_access();
    process_inner.is_zombie = true;
    process_inner.exit_code = exit_code;
    // 与 exit_current_and_run_next 对齐：exit_group 也必须通知父进程，
    // 否则 shell 的 wait4(-1) 只能靠 50ms 定时器轮询，唤醒丢失时会表现为卡死。
    if let Some(parent) = process_inner.parent.as_ref().and_then(|p| p.upgrade()) {
        let parent_pid = parent.getpid();
        let mut parent_inner = parent.inner_exclusive_access();
        parent_inner.enqueue_signal(SignalFlags::SIGCHLD);
        drop(parent_inner);
        wakeup_parent_main(&parent);
        info!(
            "[exit_group] pid={} zombie=true, SIGCHLD → parent pid={}",
            pid, parent_pid
        );
    } else {
        info!("[exit_group] pid={} zombie=true, no parent (orphan)", pid);
    }

    // 与单线程 exit 对齐：take 走 children → 先放 process 锁 → 再锁 INITPROC 挂接，
    // 避免 process→INIT 嵌套锁，也避免同一 child 短暂出现在两份 children 列表里。
    let adopted_children = if !Arc::ptr_eq(&process, &INITPROC) {
        core::mem::take(&mut process_inner.children)
    } else {
        Vec::new()
    };
    if !adopted_children.is_empty() {
        drop(process_inner);
        let mut initproc_inner = INITPROC.inner_exclusive_access();
        for child in adopted_children {
            child.inner_exclusive_access().parent = Some(Arc::downgrade(&INITPROC));
            initproc_inner.children.push(child);
        }
        drop(initproc_inner);
        process_inner = process.inner_exclusive_access();
    }

    // Collect user res of all threads before recycling memory_set (avoid double-free / deadlock)
    let mut recycle_res = Vec::<TaskUserRes>::new();
    let token = process_inner.memory_set.token();
    // Clone task Arcs first so we can mutably borrow memory_set while clearing tid
    let thread_tasks: Vec<_> = process_inner
        .tasks
        .iter()
        .filter_map(|t| t.as_ref().map(Arc::clone))
        .collect();
    drop(process_inner);
    for t in thread_tasks {
        remove_inactive_task(Arc::clone(&t));
        #[cfg(target_arch = "loongarch64")]
        {
            clear_ext_owner_if(&Arc::downgrade(&t));
        }
        exit_robust_list(&t);
        let addr = t.inner_exclusive_access().tid_clear_address;
        if let Some(addr) = addr {
            if !process
                .inner_exclusive_access()
                .memory_set
                .translated_byte_buffer(addr as *const u8, 4, 1)
                .is_empty()
            {
                *translated_refmut(token, addr as *mut i32) = 0;
                futex_wake_clear_child_tid(token, addr);
            }
        }
        let mut t_inner = t.inner_exclusive_access();
        if let Some(res) = t_inner.res.take() {
            recycle_res.push(res);
        }
    }
    recycle_res.clear();

    let mut process_inner = process.inner_exclusive_access();
    process_inner.children.clear();
    process_inner.memory_set.recycle_data_pages();
    flush_all();
    process_inner.fd_table.clear();
    process_inner.tasks.clear();
    drop(process_inner);

    // Must drop PCB Arc before schedule — schedule never returns
    drop(process);
    let mut _unused = TaskContext::zero_init();
    schedule(&mut _unused as *mut _);
}

fn take_pending_signal(
    process_inner: &mut process::ProcessControlBlockInner,
    task_inner: &mut task::TaskControlBlockInner,
    signum: usize,
) {
    if signal::is_rt_signal(signum) {
        if signal::dequeue_signal(&mut task_inner.signals, &mut task_inner.rt_pending, signum) {
            return;
        }
        let _ = signal::dequeue_signal(&mut process_inner.signals, &mut process_inner.rt_pending, signum);
    } else {
        let _ = signal::dequeue_signal(&mut task_inner.signals, &mut task_inner.rt_pending, signum);
        let _ = signal::dequeue_signal(&mut process_inner.signals, &mut process_inner.rt_pending, signum);
    }
}

/// Consume SIG_IGN / default-ignore signals; true if a real interrupting signal remains.
fn scan_interrupting(
    mut process_inner: &mut process::ProcessControlBlockInner,
    mut task_inner: &mut task::TaskControlBlockInner,
) -> bool {
    let force = signal::force_signal_mask();
    loop {
        let pending = process_inner.signals | task_inner.signals;
        let deliverable = (pending & !task_inner.signals_mask) | (pending & force);
        if deliverable.is_empty() {
            return false;
        }
        let signum = deliverable.bits().trailing_zeros() as usize + 1;
        if signum == 0 || signum > 64 || signum > process_inner.signals_action.len() {
            return false;
        }
        // SIGKILL / SIGSTOP cannot be caught or ignored
        if signum == 9 || signum == 19 {
            return true;
        }
        let handler = process_inner.signals_action[signum - 1].handler;
        if handler == 1 {
            take_pending_signal(&mut process_inner, &mut task_inner, signum);
            continue;
        }
        if handler != 0 {
            return true;
        }
        match signal::signal_default_action(signum) {
            signal::SignalDefaultAction::Ignore => {
                take_pending_signal(&mut process_inner, &mut task_inner, signum);
            }
            signal::SignalDefaultAction::Terminate => return true,
        }
    }
}

pub(super) fn task_has_interrupting_signal(task: &TaskControlBlock) -> bool {
    let process = task.process.upgrade().unwrap();
    let mut process_inner = process.inner_exclusive_access();
    let mut task_inner = task.inner_exclusive_access();
    scan_interrupting(&mut process_inner, &mut task_inner)
}

/// 尝试将待处理信号递送到用户空间处理函数
/// 返回 true 表示已设置信号帧（trap context 已被修改，将跳转到 handler）
pub fn deliver_signal_to_user() -> bool {
    // 先获取用户栈指针和 PC（trap context），避免后续双重借用
    #[cfg(target_arch = "riscv64")]
    let (old_sp, old_pc) = {
        let cx = current_trap_cx();
        (cx.x[2], cx.sepc)
    };
    #[cfg(target_arch = "loongarch64")]
    let (old_sp, old_pc) = {
        let cx = current_trap_cx();
        (cx.x[3], cx.era)
    };
    let process = current_process();
    let task = current_task().unwrap();
    let mut process_inner = process.inner_exclusive_access();
    let mut task_inner = task.inner_exclusive_access();
    let force = signal::force_signal_mask();

    let (signum, handler, flags, old_sigmask, orig_a0, in_syscall, trap_cx_ppn) = loop {
        let pending = process_inner.signals | task_inner.signals;
        let blocked = task_inner.signals_mask;
        let deliverable = (pending & !blocked) | (pending & force);
        if deliverable.is_empty() {
            return false;
        }
        let signum = deliverable.bits().trailing_zeros() as usize + 1;
        if signum == 0 || signum > 64 || signum > process_inner.signals_action.len() {
            return false;
        }
        let sig_flag = signal::signal_bit(signum);

        if signum == 9 {
            drop(process_inner);
            drop(task_inner);
            exit_group_current_and_run_next(-9);
            panic!("No way to get here");
        }
        if signum == 19 {
            error!("[signal] SIGSTOP is not supported, pid={}", process.getpid());
            drop(process_inner);
            drop(task_inner);
            exit_group_current_and_run_next(-19);
            panic!("No way to get here");
        }

        let action = process_inner.signals_action[signum - 1];
        let handler = action.handler;
        debug!(
            "[SIGNAL-DELIVER] pid={} tid={} signum={} handler=0x{:x} old_pc=0x{:x}",
            process.getpid(), task.tid, signum, handler, old_pc
        );

        // SIG_IGN：消费后继续找下一个
        if handler == 1 {
            take_pending_signal(&mut process_inner, &mut task_inner, signum);
            continue;
        }

        // 用户 handler
        if handler != 0 {
            take_pending_signal(&mut process_inner, &mut task_inner, signum);
            let old_sigmask = task_inner.signals_mask;
            let mut newmask = SignalFlags::from_bits_truncate(action.mask) | old_sigmask;
            if (action.flags & signal::SA_NODEFER) == 0 {
                newmask |= sig_flag;
            }
            newmask &= !(SignalFlags::SIGKILL | SignalFlags::SIGSTOP);
            task_inner.signals_mask = newmask;
            break (
                signum,
                handler,
                action.flags,
                old_sigmask,
                task_inner.orig_a0,
                task_inner.in_syscall,
                task_inner.trap_cx_ppn,
            );
        }

        // SIG_DFL：先出队再按默认动作表
        take_pending_signal(&mut process_inner, &mut task_inner, signum);
        match signal::signal_default_action(signum) {
            signal::SignalDefaultAction::Ignore => continue,
            signal::SignalDefaultAction::Terminate => {
                drop(process_inner);
                drop(task_inner);
                exit_group_current_and_run_next(-(signum as i32));
                panic!("No way to get here");
            }
        }
    };

    // 确保 sigpage 已分配（独立的 R+X+U 页面，非栈，符合 Linux 标准）
    if process_inner.sigpage_addr == 0 {
        let sigpage_va = process_inner.memory_set.find_free_area(PAGE_SIZE);
        process_inner.memory_set.insert_framed_area(
            VirtAddr::from(sigpage_va),
            VirtAddr::from(sigpage_va + PAGE_SIZE),
            MapPermission::R | MapPermission::X | MapPermission::U,
        );
        // 写入 sigreturn trampoline
        let token = process_inner.memory_set.token();
        #[cfg(target_arch = "riscv64")]
        let trampoline: [u32; 2] = [0x08b00893, 0x00000073]; // li a7, 139; ecall
        #[cfg(target_arch = "loongarch64")]
        let trampoline: [u32; 2] = [0x03822c0b, 0x002b0000]; // li.w $a7, 139; syscall 0
        *translated_refmut(token, sigpage_va as *mut [u32; 2]) = trampoline;
        process_inner.sigpage_addr = sigpage_va;
    }
    let trampoline_addr = process_inner.sigpage_addr;
    // 在用户栈上布置信号帧
    let frame_size = core::mem::size_of::<SignalUserFrame>();
    #[cfg(target_arch = "riscv64")]
    let (saved_sp, frame_base) = {
        let sp = (old_sp - frame_size) & !0xF;
        (sp, sp)
    };
    #[cfg(target_arch = "loongarch64")]
    let (saved_sp, frame_base) = {
        let sp = (old_sp - frame_size - 32) & !0xF;
        (sp, sp + 32) // 信号帧放在 shadow space 之上
    };
    let info_ptr = frame_base;
    let ucontext_ptr = (frame_base + core::mem::size_of::<SigInfo>()) & !0xF;
    task_inner.saved_trap_cx_addrs.push(ucontext_ptr);
    drop(task_inner);
    drop(process_inner);
    #[cfg(target_arch = "loongarch64")]
    sync_owned_user_ext_state(&task);
    // 在用户栈上保存当前 trap context，修改为跳转到信号处理函数
    let cx: &mut crate::trap::TrapContext = trap_cx_ppn.get_mut();
    let mut pc_to_save = old_pc;
    #[cfg(target_arch = "riscv64")]
    let a0_current = cx.x[10];
    #[cfg(target_arch = "loongarch64")]
    let a0_current = cx.x[4];
    let mut a0_to_save = a0_current;
    // 检查上一个系统调用是不是被信号撞飞的
    // https://zhuanlan.zhihu.com/p/23562304319
    if in_syscall && a0_current == -512 as isize as usize {
        if (flags & signal::SA_RESTART) != 0 {
            pc_to_save = old_pc - 4;
            a0_to_save = orig_a0;
        } else {
            // 没带 SA_RESTART，老老实实以 -EINTR 报错返回给用户态
            a0_to_save = -4 as isize as usize;
        }
    }
    #[cfg(target_arch = "riscv64")]
    let gregs = UserRegsStruct {
        pc: pc_to_save, ra: cx.x[1],    sp: old_sp, // 注意：填入信号发生前的 sp
        gp: cx.x[3],    tp: cx.x[4],    t0: cx.x[5],    t1: cx.x[6],    t2: cx.x[7],
        s0: cx.x[8],    s1: cx.x[9],    a0: a0_to_save, a1: cx.x[11],   a2: cx.x[12],
        a3: cx.x[13],   a4: cx.x[14],   a5: cx.x[15],   a6: cx.x[16],   a7: cx.x[17],
        s2: cx.x[18],   s3: cx.x[19],   s4: cx.x[20],   s5: cx.x[21],   s6: cx.x[22],
        s7: cx.x[23],   s8: cx.x[24],   s9: cx.x[25],   s10: cx.x[26],  s11: cx.x[27],
        t3: cx.x[28],   t4: cx.x[29],   t5: cx.x[30],   t6: cx.x[31],
    };
    #[cfg(target_arch = "loongarch64")]
    let gregs = LaUserRegs {
        pc: pc_to_save, ra: cx.x[1],    sp: old_sp, // 注意：填入信号发生前的 sp
        tp: cx.x[2],    a0: a0_to_save, a1: cx.x[5],    a2: cx.x[6],
        a3: cx.x[7],    a4: cx.x[8],    a5: cx.x[9],    a6: cx.x[10],   a7: cx.x[11],
        t0: cx.x[12],   t1: cx.x[13],   t2: cx.x[14],   t3: cx.x[15],
        t4: cx.x[16],   t5: cx.x[17],   t6: cx.x[18],   t7: cx.x[19],
        t8: cx.x[20],   u0: cx.x[21],   fp: cx.x[22],
        s0: cx.x[23],   s1: cx.x[24],   s2: cx.x[25],   s3: cx.x[26],
        s4: cx.x[27],   s5: cx.x[28],   s6: cx.x[29],   s7: cx.x[30],
        s8: cx.x[31],
    };
    // 4. 组装并向用户栈拷入完整的信号帧
    let user_frame = SignalUserFrame {
        info: SigInfo {
            si_signo: signum as i32,
            si_errno: 0,
            si_code: 0, // SI_USER
            _pad: [0; 128 - 12],
        },
        ucontext: UContext {
            uc_flags: 0,
            uc_link: 0,
            uc_stack: Stack_t { ss_sp: 0, ss_flags: 0, ss_size: 0 },
            // Linux sigset_t layout matches SignalFlags (signal N -> bit N-1)
            uc_sigmask: Sigset_t { signals: [old_sigmask.bits()] },
            paddings: [0; 1024 / 8 - core::mem::size_of::<Sigset_t>()],
            uc_mcontext: MContext {
                gregs,
                #[cfg(target_arch = "riscv64")]
                fpregs: cx.fpu_regs,
                #[cfg(target_arch = "loongarch64")]
                fpregs: cx.lsx_to_fpregs(),
                #[cfg(target_arch = "loongarch64")]
                lsxregs: cx.lsx_regs,
            },
        },
    };
    // 写入用户栈
    let mut bufs = current_process().inner_exclusive_access().memory_set.translated_byte_buffer(frame_base as *mut u8, core::mem::size_of::<SignalUserFrame>(), 1);
    let src = &user_frame as *const SignalUserFrame as *const u8;
    let mut offset = 0;
    for buf in bufs.iter_mut() {
        let end = (offset + buf.len()).min(core::mem::size_of::<SignalUserFrame>());
        buf.copy_from_slice(unsafe { core::slice::from_raw_parts(src.add(offset), end - offset) });
        offset = end;
    }
    cx.x[1] = trampoline_addr; // ra = trampoline return address
    #[cfg(target_arch = "riscv64")]
    {
        cx.x[2] = saved_sp;        // sp
        cx.x[10] = signum;         // a0 = signum
        cx.x[11] = info_ptr;       // a1 = siginfo_t
        cx.x[12] = ucontext_ptr;   // a2 = ucontext_t
        cx.sepc = handler;
    }
    #[cfg(target_arch = "loongarch64")]
    {
        cx.x[3] = saved_sp;        // sp
        cx.x[4] = signum;          // a0 = signum
        cx.x[5] = info_ptr;        // a1 = siginfo_t
        cx.x[6] = ucontext_ptr;    // a2 = ucontext_t
        cx.era = handler;
    }
    true
}

/// Clear ignored / default-ignore pending signals and report whether any
/// remaining unmasked signal should interrupt a blocking syscall.
pub fn current_task_has_interrupting_signal() -> bool {
    match current_task() {
        Some(task) => task_has_interrupting_signal(&task),
        None => false,
    }
}

/// Add signal to the current task (thread-private pending)
pub fn current_add_signal(signal: SignalFlags) {
    let Some(task) = current_task() else { return };
    let mut task_inner = task.inner_exclusive_access();
    task_inner.enqueue_signal(signal);
}

/// Linux `force_sig` / `force_sig_fault`: kernel-generated synchronous fault.
/// If ignored or blocked, reset handler to SIG_DFL and unblock so this instruction
/// can be disposed of; otherwise leave handler/mask alone and just enqueue.
pub fn force_sync_signal(signal: SignalFlags) {
    let process = current_process();
    let task = current_task().unwrap() ;
    let mut process_inner = process.inner_exclusive_access();
    let mut task_inner = task.inner_exclusive_access();
    let signum = signal.bits().trailing_zeros() as usize + 1;
    if signum == 0 || signum > 64 {
        return;
    }
    let handler = process_inner.signals_action[signum - 1].handler;
    let blocked = (task_inner.signals_mask & signal).bits() != 0;
    if handler == 1 || blocked {
        process_inner.signals_action[signum - 1].handler = 0;
        task_inner.signals_mask &= !signal;
    }
    task_inner.enqueue_signal(signal);
}

/// the inactive(blocked) tasks are removed when the PCB is deallocated.(called by exit_current_and_run_next)
pub fn remove_inactive_task(task: Arc<TaskControlBlock>) {
    remove_task(Arc::clone(&task));
    trace!("kernel: remove_inactive_task .. remove_timer");
    remove_timer(Arc::clone(&task));
}

/// When a process exits, it should log at acct file
pub fn record_exit(exit_code: u32, comm: &str) {
    let acct_guard = ACCT_FILE.lock();
    if let Some(file) = acct_guard.as_ref() {
        let mut ac_comm = [0u8; 17];
        let bytes = comm.as_bytes();
        let len = bytes.len().min(17);
        ac_comm[..len].copy_from_slice(&bytes[..len]);
        let record = AcctRecord {
            ac_flag: 0,
            ac_uid: 0,
            ac_gid: 0,
            ac_tty: 0,
            ac_btime: 0,
            ac_utime: 1,
            ac_stime: 1,
            ac_etime: 1,
            ac_mem: 0,
            ac_io: 0,
            ac_rw: 0,
            ac_minflt: 0,
            ac_majflt: 0,
            ac_swaps: 0,
            ac_exitcode: exit_code << 8,
            ac_comm,
            ac_pad: [0; 10],
        };
        let bytes = unsafe {
            core::slice::from_raw_parts(
                &record as *const AcctRecord as *const u8,
                core::mem::size_of::<AcctRecord>(),
            )
        };
        let _ = file.write_any(bytes);
    }
}

const FUTEX_WAITERS: u32 = 0x8000_0000;
const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;
const ROBUST_LIST_LIMIT: usize = 2048;

fn copy_from_user(process: &Arc<ProcessControlBlock>, ptr: usize, buf: &mut [u8]) -> usize {
    if ptr == 0 || buf.is_empty() {
        return 0;
    }
    let slices = process
        .inner_exclusive_access()
        .memory_set
        .translated_byte_buffer(ptr as *const u8, buf.len(), 0);
    let mut off = 0;
    for s in slices.iter() {
        if off >= buf.len() {
            break;
        }
        let n = s.len().min(buf.len() - off);
        buf[off..off + n].copy_from_slice(&s[..n]);
        off += n;
    }
    off
}

fn handle_futex_death(process: &Arc<ProcessControlBlock>, token: usize, uaddr: usize, owner_tid: u32) {
    if uaddr == 0 || uaddr % 4 != 0 {
        return;
    }
    let mut val_buf = [0u8; 4];
    if copy_from_user(process, uaddr, &mut val_buf) != 4 {
        return;
    }
    let val = u32::from_le_bytes(val_buf);
    if val & FUTEX_TID_MASK != owner_tid {
        return;
    }
    *translated_refmut(token, uaddr as *mut u32) = (val & FUTEX_WAITERS) | FUTEX_OWNER_DIED;
    if val & FUTEX_WAITERS == 0 {
        return;
    }
    futex_wake_one_key(crate::timer::FutexKey {
        private: true,
        space: token,
        addr: uaddr,
    });
    if let Some(pa) = PageTable::from_token(token).translate_va(VirtAddr::from(uaddr)) {
        futex_wake_one_key(crate::timer::FutexKey {
            private: false,
            space: 0,
            addr: usize::from(pa),
        });
    }
}

fn futex_wake_one_key(key: crate::timer::FutexKey) {
    let mut queue = FUTEX_QUEUE.lock();
    let waiters = match queue.get_mut(&key) {
        Some(w) => w,
        None => return,
    };
    let mut to_wake = None;
    while !waiters.is_empty() {
        let inner = waiters[0].task.inner_exclusive_access();
        let skip = inner.exit_code.is_some() || inner.task_status == TaskStatus::Running;
        drop(inner);
        if skip {
            let w = waiters.remove(0);
            *w.task.inner_exclusive_access().futex_key.lock() = None;
            continue;
        }
        to_wake = Some(waiters.remove(0));
        break;
    }
    if waiters.is_empty() {
        queue.remove(&key);
    }
    drop(queue);
    if let Some(w) = to_wake {
        *w.task.inner_exclusive_access().futex_key.lock() = None;
        crate::task::wakeup_task(w.task);
    }
}

/// 线程退出/exec 时走 robust list：给仍持有的锁打 OWNER_DIED 并唤醒等待者
pub fn exit_robust_list(task: &Arc<TaskControlBlock>) {
    let process = match task.process.upgrade() {
        Some(p) => p,
        None => return,
    };
    let head = task.inner_exclusive_access().robust_list_head;
    if head == 0 {
        return;
    }
    let owner_tid = task.tid as u32;
    let token = process.inner_exclusive_access().memory_set.token();

    let mut head_buf = [0u8; 24];
    if copy_from_user(&process, head, &mut head_buf) != 24 {
        task.inner_exclusive_access().robust_list_head = 0;
        task.inner_exclusive_access().robust_list_len = 0;
        return;
    }
    let mut entry = usize::from_le_bytes(head_buf[0..8].try_into().unwrap());
    let futex_offset = isize::from_le_bytes(head_buf[8..16].try_into().unwrap());
    let pending = usize::from_le_bytes(head_buf[16..24].try_into().unwrap());

    let mut limit = ROBUST_LIST_LIMIT;
    while entry != 0 && entry != head && limit > 0 {
        limit -= 1;
        let mut next_buf = [0u8; 8];
        if copy_from_user(&process, entry, &mut next_buf) != 8 {
            break;
        }
        let next_raw = usize::from_le_bytes(next_buf);
        let next = next_raw & !1;
        let pi = next_raw & 1 != 0;
        if !pi && entry != pending {
            let uaddr = (entry as isize).wrapping_add(futex_offset) as usize;
            handle_futex_death(&process, token, uaddr, owner_tid);
        }
        if next == entry {
            break;
        }
        entry = next;
    }
    if pending != 0 {
        let mut pend_buf = [0u8; 8];
        if copy_from_user(&process, pending, &mut pend_buf) == 8 && usize::from_le_bytes(pend_buf) & 1 == 0 {
            let uaddr = (pending as isize).wrapping_add(futex_offset) as usize;
            handle_futex_death(&process, token, uaddr, owner_tid);
        }
    }
    let mut task_inner = task.inner_exclusive_access();
    task_inner.robust_list_head = 0;
    task_inner.robust_list_len = 0;
}

/// 线程退出时唤醒等待在 clear_child_tid 上的 pthread_join（Linux 只 wake 1 个）
pub fn futex_wake_clear_child_tid(token: usize, addr: usize) {
    futex_wake_one_key(crate::timer::FutexKey {
        private: true,
        space: token,
        addr,
    });
}

// use self::id::TaskUserRes;
pub use context::TaskContext;
pub use id::{
    alloc_global_tid, kstack_alloc, pid_alloc, get_pid_list,
    KernelStack, PidHandle,
    INIT_PID, IDLE_PID
};
pub use manager::{
    add_task, pid2process, uid2processes, tid2task, remove_from_pid2process, pgid2processes, remove_task, wakeup_task, wakeup_parent_main,
    highest_ready_rt_priority, PID2PCB
};
pub use signal::{SignalFlags, SIGSET_SIZE, enqueue_signal, rt_pending_total, is_rt_signal};
pub use processor::{cpu_idle_loop, current_kstack_top, current_process, current_task, current_trap_cx, current_user_token, defer_current_task_release, init_processor_for_hart, restore_current_task, run_tasks, schedule, take_current_task};
#[cfg(target_arch = "riscv64")]
pub use processor::current_trap_cx_user_va;
#[cfg(target_arch = "loongarch64")]
pub use processor::current_trap_cx_pa;
pub use task::{TaskControlBlock, TaskStatus};
pub use cred::{
    Cred, FileCaps, parse_id_arg, check_parent_setgid,
    CAP_CHOWN, CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH, CAP_FOWNER, CAP_FSETID, CAP_IPC_OWNER,
    CAP_KILL, CAP_MASK_ALL, CAP_MASK_HIGH, CAP_MASK_LOW, CAP_SETGID, CAP_SETPCAP, CAP_SETUID,
    CAP_SYS_ADMIN, CAP_SYS_BOOT, CAP_SYS_CHROOT, CAP_SYS_NICE, CAP_SYS_PACCT, CAP_SYS_TIME,
    R_OK, S_ISGID, S_ISUID, S_IXGRP, S_ISVTX, SECBIT_KEEP_CAPS, SECBIT_KEEP_CAPS_LOCKED, SECBIT_NOROOT,
    SECBIT_NOROOT_LOCKED, SECBIT_NO_SETUID_FIXUP, SECBIT_NO_SETUID_FIXUP_LOCKED, W_OK, X_OK
};
pub use process::{ProcessControlBlock, RUsage, O_PATH_FD_FLAG};
