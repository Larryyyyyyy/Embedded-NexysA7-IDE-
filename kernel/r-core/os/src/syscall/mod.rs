//! Implementation of syscalls
//!
//! The single entry point to all system calls, [`syscall()`], is called
//! whenever userspace wishes to perform a system call using the `ecall`
//! instruction. In this case, the processor raises an 'Environment call from
//! U-mode' exception, which is handled as one of the cases in
//! [`crate::trap::trap_handler`].
//!
//! For clarity, each single syscall is implemented as its own function, named
//! `sys_` then the name of the syscall. You can find functions like this in
//! submodules, and you should also implement syscalls this way.
/// getcwd syscall
pub const SYSCALL_GETCWD: usize = 17;
/// lookup_dcookie syscall
pub const SYSCALL_LOOKUP_DCOOKIE: usize = 18;
/// eventfd2 syscall
pub const SYSCALL_EVENTFD2: usize = 19;
/// epoll_create1 syscall
pub const SYSCALL_EPOLL_CREATE1: usize = 20;
/// epoll_ctl syscall
pub const SYSCALL_EPOLL_CTL: usize = 21;
/// epoll_pwait syscall
pub const SYSCALL_EPOLL_PWAIT: usize = 22;
/// dup syscall
pub const SYSCALL_DUP: usize = 23;
/// dup3 syscall
pub const SYSCALL_DUP3: usize = 24;
/// fcntl syscall
pub const SYSCALL_FCNTL: usize = 25;
/// setxattr syscall
pub const SYSCALL_SETXATTR: usize = 5;
/// lsetxattr syscall
pub const SYSCALL_LSETXATTR: usize = 6;
/// fsetxattr syscall
pub const SYSCALL_FSETXATTR: usize = 7;
/// inotify_init1 syscall
pub const SYSCALL_INOTIFY_INIT1: usize = 26;
/// inotify_add_watch syscall
pub const SYSCALL_INOTIFY_ADD_WATCH: usize = 27;
/// inotify_rm_watch syscall
pub const SYSCALL_INOTIFY_RM_WATCH: usize = 28;
/// ioctl syscall
pub const SYSCALL_IOCTL: usize = 29;
/// ioprio_set syscall
pub const SYSCALL_IOPRIO_SET: usize = 30;
/// ioprio_get syscall
pub const SYSCALL_IOPRIO_GET: usize = 31;
/// flock syscall
pub const SYSCALL_FLOCK: usize = 32;
/// mknodat syscall
pub const SYSCALL_MKNODAT: usize = 33;
/// mkdirat syscall
pub const SYSCALL_MKDIRAT: usize = 34;
/// RISC-V hardware capability probing syscall.
pub const SYSCALL_RISCV_HWPROBE: usize = 258;
/// unlinkat syscall
pub const SYSCALL_UNLINKAT: usize = 35;
/// symlinkat syscall
pub const SYSCALL_SYMLINKAT: usize = 36;
/// linkat syscall
pub const SYSCALL_LINKAT: usize = 37;
/// umount syscall
pub const SYSCALL_UMOUNT: usize = 39;
/// mount syscall
pub const SYSCALL_MOUNT: usize = 40;
/// statfs syscall
pub const SYSCALL_STATFS: usize = 43;
/// fstatfs syscall
pub const SYSCALL_FSTATFS: usize = 44;
/// truncate syscall
pub const SYSCALL_TRUNCATE: usize = 45;
/// ftruncate syscall
pub const SYSCALL_FTRUNCATE: usize = 46;
/// fallocate syscall
pub const SYSCALL_FALLOCATE: usize = 47;
/// faccessat syscall
pub const SYSCALL_FACCESSAT: usize = 48;
/// chdir syscall
pub const SYSCALL_CHDIR: usize = 49;
/// fchdir syscall
pub const SYSCALL_FCHDIR: usize = 50;
/// chroot syscall
pub const SYSCALL_CHROOT: usize = 51;
/// fchmod syscall
pub const SYSCALL_FCHMOD: usize = 52;
/// fchmodat syscall
pub const SYSCALL_FCHMODAT: usize = 53;
/// fchownat syscall
pub const SYSCALL_FCHOWNAT: usize = 54;
/// fchown syscall
pub const SYSCALL_FCHOWN: usize = 55;
/// openat syscall
pub const SYSCALL_OPENAT: usize = 56;
/// close syscall
pub const SYSCALL_CLOSE: usize = 57;
/// pipe syscall
pub const SYSCALL_PIPE: usize = 59;
/// getdents syscall
pub const SYSCALL_GETDENTS: usize = 61;
/// lseek syscall
pub const SYSCALL_LSEEK: usize = 62;
/// read syscall
pub const SYSCALL_READ: usize = 63;
/// write syscall
pub const SYSCALL_WRITE: usize = 64;
/// readv syscall
pub const SYSCALL_READV: usize = 65;
/// writev syscall
pub const SYSCALL_WRITEV: usize = 66;
/// pread64 syscall
pub const SYSCALL_PREAD64: usize = 67;
/// pwrite64 syscall
pub const SYSCALL_PWRITE64: usize = 68;
/// preadv syscall
pub const SYSCALL_PREADV: usize = 69;
/// pwritev syscall
pub const SYSCALL_PWRITEV: usize = 70;
/// sendfile syscall
pub const SYSCALL_SENDFILE: usize = 71;
/// pselect6 syscall
pub const SYSCALL_PSELECT6: usize = 72;
/// ppoll syscall
pub const SYSCALL_PPOLL: usize = 73;
/// signalfd4 syscall
pub const SYSCALL_SIGNALFD4: usize = 74;
/// vmsplice syscall
pub const SYSCALL_VMSPLICE: usize = 75;
/// splice syscall
pub const SYSCALL_SPLICE: usize = 76;
/// tee syscall
pub const SYSCALL_TEE: usize = 77;
/// readlinkat syscall
pub const SYSCALL_READLINKAT: usize = 78;
/// fstatat syscall
pub const SYSCALL_FSTATAT: usize = 79;
/// fstat syscall
pub const SYSCALL_FSTAT: usize = 80;
/// sync syscall
pub const SYSCALL_SYNC: usize = 81;
/// fsync syscall
pub const SYSCALL_FSYNC: usize = 82;
/// fdatasync syscall
pub const SYSCALL_FDATASYNC: usize = 83;
/// timerfd_create syscall
pub const SYSCALL_TIMERFD_CREATE: usize = 85;
/// timerfd_settime syscall
pub const SYSCALL_TIMERFD_SETTIME: usize = 86;
/// timerfd_gettime syscall
pub const SYSCALL_TIMERFD_GETTIME: usize = 87;
/// utimensat syscall
pub const SYSCALL_UTIMENSAT: usize = 88;
/// acct syscall
pub const SYSCALL_ACCT: usize = 89;
/// capget syscall
pub const SYSCALL_CAPGET: usize = 90;
/// capset syscall
pub const SYSCALL_CAPSET: usize = 91;
/// personality syscall
pub const SYSCALL_PERSONALITY: usize = 92;
/// exit syscall
pub const SYSCALL_EXIT: usize = 93;
/// exit_group syscall
pub const SYSCALL_EXIT_GROUP: usize = 94;
/// set_tid_address syscall
pub const SYSCALL_SET_TID_ADDRESS: usize = 96;
/// futex syscall
pub const SYSCALL_FUTEX: usize = 98;
/// set_robust_list
pub const SYSCALL_SET_ROBUST_LIST: usize = 99;
/// get_robust_list
pub const SYSCALL_GET_ROBUST_LIST: usize = 100;
/// nanosleep syscall
pub const SYSCALL_NANOSLEEP: usize = 101;
/// getitimer syscall
pub const SYSCALL_GETITIMER: usize = 102;
/// setitimer syscall
pub const SYSCALL_SETITIMER: usize = 103;
/// timer_create syscall
pub const SYSCALL_TIMER_CREATE: usize = 107;
/// timer_settime syscall
pub const SYSCALL_TIMER_SETTIME: usize = 108;
/// timer_gettime syscall
pub const SYSCALL_TIMER_GETTIME: usize = 109;
/// timer_getoverrun syscall
pub const SYSCALL_TIMER_GETOVERRUN: usize = 110;
/// timer_delete syscall
pub const SYSCALL_TIMER_DELETE: usize = 111;
/// clock_settime
pub const SYSCALL_CLOCK_SETTIME: usize = 112;
/// clock_gettime
pub const SYSCALL_CLOCK_GETTIME: usize = 113;
/// clock_getres
pub const SYSCALL_CLOCK_GETRES: usize = 114;
/// clock_nanosleep syscall
pub const SYSCALL_CLOCK_NANOSLEEP: usize = 115;
/// syslog syscall
pub const SYSCALL_SYSLOG: usize = 116;
/// sched_setparam syscall
pub const SYSCALL_SCHED_SETPARAM: usize = 118;
/// sched_setscheduler syscall
pub const SYSCALL_SCHED_SETSCHEDULER: usize = 119;
/// sched_getscheduler syscall
pub const SYSCALL_SCHED_GETSCHEDULER: usize = 120;
/// sched_getparam syscall
pub const SYSCALL_SCHED_GETPARAM: usize = 121;
/// sched_setaffinity syscall
pub const SYSCALL_SCHED_SETAFFINITY: usize = 122;
/// sched_getaffinity syscall
pub const SYSCALL_SCHED_GETAFFINITY: usize = 123;
/// yield syscall
pub const SYSCALL_YIELD: usize = 124;
/// kill syscall
pub const SYSCALL_KILL: usize = 129;
/// tkill syscall
pub const SYSCALL_TKILL: usize = 130;
/// tgkill syscall
pub const SYSCALL_TGKILL: usize = 131;
/// sigaltstack syscall
pub const SYSCALL_SIGALTSTACK: usize = 132;
/// rt_sigsuspend syscall
pub const SYSCALL_RT_SIGSUSPEND: usize = 133;
/// sigaction syscall
pub const SYSCALL_SIGACTION: usize = 134;
/// sigprocmask syscall
pub const SYSCALL_SIGPROCMASK: usize = 135;
/// sigtimedwait syscall
pub const SYSCALL_SIGTIMEDWAIT: usize = 137;
/// sigreturn syscall
pub const SYSCALL_SIGRETURN: usize = 139;
/// set priority syscall
pub const SYSCALL_SETPRIORITY: usize = 140;
/// getpriority syscall
pub const SYSCALL_GETPRIORITY: usize = 141;
/// reboot syscall
pub const SYSCALL_REBOOT: usize = 142;
/// setregid syscall
pub const SYSCALL_SETREGID: usize = 143;
/// setgid syscall
pub const SYSCALL_SETGID: usize = 144;
/// setreuid syscall
pub const SYSCALL_SETREUID: usize = 145;
/// setuid syscall
pub const SYSCALL_SETUID: usize = 146;
/// setresuid syscall
pub const SYSCALL_SETRESUID: usize = 147;
/// getresuid syscall
pub const SYSCALL_GETRESUID: usize = 148;
/// setresgid syscall
pub const SYSCALL_SETRESGID: usize = 149;
/// getresgid syscall
pub const SYSCALL_GETRESGID: usize = 150;
/// setfsuid syscall
pub const SYSCALL_SETFSUID: usize = 151;
/// setfsgid syscall
pub const SYSCALL_SETFSGID: usize = 152;
/// times syscall
pub const SYSCALL_TIMES: usize = 153;
/// setpgid syscall
pub const SYSCALL_SETPGID: usize = 154;
/// getpgid syscall
pub const SYSCALL_GETPGID: usize = 155;
/// getsid syscall
pub const SYSCALL_GETSID: usize = 156;
/// setsid syscall
pub const SYSCALL_SETSID: usize = 157;
/// getgroups syscall
pub const SYSCALL_GETGROUPS: usize = 158;
/// setgroups syscall
pub const SYSCALL_SETGROUPS: usize = 159;
/// uname syscall
pub const SYSCALL_UNAME: usize = 160;
/// sethostname syscall
pub const SYSCALL_SETHOSTNAME: usize = 161;
/// setdomainname syscall
pub const SYSCALL_SETDOMAINNAME: usize = 162;
/// getrlimit syscall
pub const SYSCALL_GETRLIMIT: usize = 163;
/// setrlimit syscall
pub const SYSCALL_SETRLIMIT: usize = 164;
/// getrusage syscall
pub const SYSCALL_GETRUSAGE: usize = 165;
/// umask syscall
pub const SYSCALL_UMASK: usize = 166;
/// prctl syscall
pub const SYSCALL_PRCTL: usize = 167;
/// getcpu syscall
pub const SYSCALL_GETCPU: usize = 168;
/// gettimeofday syscall
pub const SYSCALL_GETTIMEOFDAY: usize = 169;
/// adjtimex syscall
pub const SYSCALL_ADJTIMEX: usize = 171;
/// getpid syscall
pub const SYSCALL_GETPID: usize = 172;
/// getppid syscall
pub const SYSCALL_GETPPID: usize = 173;
/// getppid syscall
pub const SYSCALL_GETUID: usize = 174;
/// getppid syscall
pub const SYSCALL_GETEUID: usize = 175;
/// getppid syscall
pub const SYSCALL_GETGID: usize = 176;
/// getppid syscall
pub const SYSCALL_GETEGID: usize = 177;
/// gettid syscall
pub const SYSCALL_GETTID: usize = 178;
/// sysinfo syscall
pub const SYSCALL_SYSINFO: usize = 179;
/// mq_open syscall
pub const SYSCALL_MQ_OPEN: usize = 180;
/// mq_unlink syscall
pub const SYSCALL_MQ_UNLINK: usize = 181;
/// mq_timedsend syscall
pub const SYSCALL_MQ_TIMEDSEND: usize = 182;
/// mq_timedreceive syscall
pub const SYSCALL_MQ_TIMEDRECEIVE: usize = 183;
/// mq_notify syscall
pub const SYSCALL_MQ_NOTIFY: usize = 184;
/// msgget syscall
pub const SYSCALL_MSGGET: usize = 186;
/// msgctl syscall
pub const SYSCALL_MSGCTL: usize = 187;
/// msgrcv syscall
pub const SYSCALL_MSGRCV: usize = 188;
/// msgsnd syscall
pub const SYSCALL_MSGSND: usize = 189;
/// shmget syscall
pub const SYSCALL_SHMGET: usize = 194;
///shmctl syscall
pub const SYSCALL_SHMCTL: usize = 195;
/// shmat syscall
pub const SYSCALL_SHMAT: usize = 196;
/// shmdt syscall
pub const SYSCALL_SHMDT: usize = 197;
/// socket syscall
pub const SYSCALL_SOCKET: usize = 198;
/// socketpair syscall
pub const SYSCALL_SOCKETPAIR: usize = 199;
/// bind syscall
pub const SYSCALL_BIND: usize = 200;
/// listen syscall
pub const SYSCALL_LISTEN: usize = 201;
/// accept syscall
pub const SYSCALL_ACCEPT: usize = 202;
/// connect syscall
pub const SYSCALL_CONNECT: usize = 203;
/// getsockname syscall
pub const SYSCALL_GETSOCKNAME: usize = 204;
/// getpeername syscall
pub const SYSCALL_GETPEERNAME: usize = 205;
/// sendto syscall
pub const SYSCALL_SENDTO: usize = 206;
/// recvfrom syscall
pub const SYSCALL_RECVFROM: usize = 207;
/// setsockopt syscall
pub const SYSCALL_SETSOCKOPT: usize = 208;
/// getsockopt syscall
pub const SYSCALL_GETSOCKOPT: usize = 209;
/// shutdown syscall
pub const SYSCALL_SHUTDOWN: usize = 210;
/// sendmsg syscall
pub const SYSCALL_SENDMSG: usize = 211;
/// recvmsg syscall
pub const SYSCALL_RECVMSG: usize = 212;
/// readahead syscall
pub const SYSCALL_READAHEAD: usize = 213;
/// brk syscall
pub const SYSCALL_BRK: usize = 214;
/// munmap syscall
pub const SYSCALL_MUNMAP: usize = 215;
/// mremap syscall
pub const SYSCALL_MREMAP: usize = 216;
/// add_key syscall
pub const SYSCALL_ADD_KEY: usize = 217;
/// request_key syscall
pub const SYSCALL_REQUEST_KEY: usize = 218;
/// keyctl syscall
pub const SYSCALL_KEYCTL: usize = 219;
/// clone syscall
pub const SYSCALL_CLONE: usize = 220;
/// exec syscall
pub const SYSCALL_EXEC: usize = 221;
/// mmap syscall
pub const SYSCALL_MMAP: usize = 222;
/// fadvise64 syscall
pub const SYSCALL_FADVISE64: usize = 223;
/// mprotect syscall
pub const SYSCALL_MPROTECT: usize = 226;
/// msync syscall
pub const SYSCALL_MSYNC: usize = 227;
/// mlock syscall
pub const SYSCALL_MLOCK: usize = 228;
/// munlock syscall
pub const SYSCALL_MUNLOCK: usize = 229;
/// mlockall syscall
pub const SYSCALL_MLOCKALL: usize = 230;
/// mincore syscall
pub const SYSCALL_MINCORE: usize = 232;
/// madvise syscall
pub const SYSCALL_MADVISE: usize = 233;
/// get_mempolicy stub
pub const SYSCALL_GET_MEMPOLICY: usize = 236;
/// perf_event_open syscall
pub const SYSCALL_PERF_EVENT_OPEN: usize = 241;
/// accept4 syscall
pub const SYSCALL_ACCEPT4: usize = 242;
/// waitpid syscall
pub const SYSCALL_WAITPID: usize = 260;
/// prlimit64 syscall
pub const SYSCALL_PRLIMIT64: usize = 261;
/// fanotify_init syscall
pub const SYSCALL_FANOTIFY_INIT: usize = 262;
/// fanotify_mark syscall
pub const SYSCALL_FANOTIFY_MARK: usize = 263;
/// name_to_handle_at syscall
pub const SYSCALL_NAME_TO_HANDLE_AT: usize = 264;
/// open_by_handle_at syscall
pub const SYSCALL_OPEN_BY_HANDLE_AT: usize = 265;
/// clock_adjtime syscall
pub const SYSCALL_CLOCK_ADJTIME: usize = 266;
/// kcmp syscall
pub const SYSCALL_KCMP: usize = 272;
/// renameat2 syscall
pub const SYSCALL_RENAMEAT2: usize = 276;
/// getrandom syscall
pub const SYSCALL_GETRANDOM: usize = 278;
/// memfd_create syscall
pub const SYSCALL_MEMFD_CREATE: usize = 279;
/// bpf syscall
pub const SYSCALL_BPF: usize = 280;
/// userfaultfd syscall
pub const SYSCALL_USERFAULTFD: usize = 282;
/// membarrier syscall
pub const SYSCALL_MEMBARRIER: usize = 283;
/// mlock2 syscall
pub const SYSCALL_MLOCK2: usize = 284;
/// statx syscall
pub const SYSCALL_STATX: usize = 291;
/// rseq (restartable sequences) syscall
pub const SYSCALL_RSEQ: usize = 293;
/// spawn syscall
pub const SYSCALL_SPAWN: usize = 400;
/// pidfd_send_signal syscall
pub const SYSCALL_PIDFD_SEND_SIGNAL: usize = 424;
/// io_uring_setup syscall
pub const SYSCALL_IO_URING_SETUP: usize = 425;
/// open_tree syscall
pub const SYSCALL_OPEN_TREE: usize = 428;
/// fsopen syscall
pub const SYSCALL_FSOPEN: usize = 430;
/// fspick syscall
pub const SYSCALL_FSPICK: usize = 433;
/// pidfd_open syscall
pub const SYSCALL_PIDFD_OPEN: usize = 434;
/// clone3 syscall (modern struct-based clone, glibc >= 2.34)
pub const SYSCALL_CLONE3: usize = 435;
/// pidfd_getfd syscall
pub const SYSCALL_PIDFD_GETFD: usize = 438;
/// faccessat2 syscall
pub const SYSCALL_FACCESSAT2: usize = 439;
/// thread_create syscall
pub const SYSCALL_THREAD_CREATE: usize = 460;
/// waittid syscall
pub const SYSCALL_WAITTID: usize = 462;
/// mutex_create syscall
pub const SYSCALL_MUTEX_CREATE: usize = 463;
/// mutex_lock syscall
pub const SYSCALL_MUTEX_LOCK: usize = 464;
/// mutex_unlock syscall
pub const SYSCALL_MUTEX_UNLOCK: usize = 466;
/// semaphore_create syscall
pub const SYSCALL_SEMAPHORE_CREATE: usize = 467;
/// semaphore_up syscall
pub const SYSCALL_SEMAPHORE_UP: usize = 468;
/// enable deadlock detect syscall
pub const SYSCALL_ENABLE_DEADLOCK_DETECT: usize = 469;
/// semaphore_down syscall
pub const SYSCALL_SEMAPHORE_DOWN: usize = 470;
/// condvar_create syscall
pub const SYSCALL_CONDVAR_CREATE: usize = 471;
/// condvar_signal syscall
pub const SYSCALL_CONDVAR_SIGNAL: usize = 472;
/// condvar_wait syscallca
pub const SYSCALL_CONDVAR_WAIT: usize = 473;

pub mod errno;
mod cred;
mod epoll;
mod fanotify;
mod fs;
mod inotify;
mod key;
mod klog;
mod mm;
mod mq;
mod pidfd;
mod process;
mod shm;
mod signal;
mod socket;
mod sync;
mod sys;
mod thread;
mod timer;
mod access;
mod unrealize_fs;
use access::*;
use cred::*;
use epoll::*;
use fanotify::*;
use fs::*;
use inotify::*;
use key::*;
use klog::*;
use mm::*;
use mq::*;
use pidfd::*;
use process::*;
use shm::*;
use signal::*;
use socket::*;
use sync::*;
use sys::*;
use thread::*;
use timer::*;
use unrealize_fs::*;

/// last syscall id for debugging (set on entry to syscall)
pub static LAST_SYSCALL_ID: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// handle syscall exception with `syscall_id` and other arguments
pub fn syscall(syscall_id: usize, args: [usize; 6]) -> isize {
    // record last syscall id for debugging from other modules
    if syscall_id != SYSCALL_YIELD {
        LAST_SYSCALL_ID.store(syscall_id, core::sync::atomic::Ordering::SeqCst);
    }
    crate::task::current_task().unwrap().inner_exclusive_access().orig_a0 = args[0];
    let ret =
    match syscall_id {
        SYSCALL_LOOKUP_DCOOKIE => sys_lookup_dcookie(),
        SYSCALL_EVENTFD2 => sys_eventfd2(args[0], args[1]),
        SYSCALL_EPOLL_CREATE1 => sys_epoll_create1(args[0]),
        SYSCALL_EPOLL_CTL => sys_epoll_ctl(args[0], args[1], args[2], args[3] as *const u8),
        SYSCALL_EPOLL_PWAIT => sys_epoll_pwait(args[0], args[1] as *const u8, args[2], args[3] as isize),
        SYSCALL_GETCWD => sys_getcwd(args[0] as *mut u8, args[1] as u32),
        SYSCALL_DUP => sys_dup(args[0]),
        SYSCALL_DUP3 => sys_dup3(args[0], args[1], args[2]),
        SYSCALL_FCNTL => sys_fcntl(args[0] as usize, args[1] as usize, args[2] as usize),
        SYSCALL_SETXATTR => sys_setxattr(args[0] as *const u8, args[1] as *const u8, args[2] as *const u8, args[3] as usize, args[4] as usize),
        SYSCALL_LSETXATTR => sys_lsetxattr(args[0] as *const u8, args[1] as *const u8, args[2] as *const u8, args[3] as usize, args[4] as usize),
        SYSCALL_FSETXATTR => sys_fsetxattr(args[0] as isize, args[1] as *const u8, args[2] as *const u8, args[3] as usize, args[4] as usize),
        SYSCALL_INOTIFY_INIT1 => sys_inotify_init1(args[0]),
        SYSCALL_INOTIFY_ADD_WATCH => sys_inotify_add_watch(args[0] as isize, args[1] as *const u8, args[2] as u32),
        SYSCALL_INOTIFY_RM_WATCH => sys_inotify_rm_watch(args[0] as isize, args[1] as i32),
        SYSCALL_IOCTL => sys_ioctl(args[0] as usize, args[1] as u32, args[2] as usize),
        SYSCALL_IOPRIO_SET => sys_ioprio_set(args[0] as i32, args[1] as i32, args[2] as i32),
        SYSCALL_IOPRIO_GET => sys_ioprio_get(args[0] as i32, args[1] as i32),
        SYSCALL_FLOCK => sys_flock(args[0] as isize, args[1] as usize),
        SYSCALL_MKNODAT => sys_mknodat(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3] as u32),
        SYSCALL_MKDIRAT => sys_mkdirat(args[0] as isize, args[1] as *const u8, args[2] as u32),
        // Let glibc fall back to its generic RISC-V capability detection.
        SYSCALL_RISCV_HWPROBE => -38,
        SYSCALL_UNLINKAT => sys_unlinkat(args[0] as isize, args[1] as *const u8, args[2] as u32),
        SYSCALL_SYMLINKAT => sys_symlinkat(args[0] as *const u8, args[1] as isize, args[2] as *const u8, args[3] as u32),
        SYSCALL_LINKAT => sys_linkat(args[0] as isize, args[1] as *const u8, args[2] as isize, args[3] as *const u8, args[4] as u32),
        SYSCALL_RENAMEAT2 => sys_renameat2(args[0] as isize, args[1] as *const u8, args[2] as isize, args[3] as *const u8, args[4] as u32),
        SYSCALL_KCMP => sys_kcmp(args[0] as i32, args[1] as i32, args[2] as i32, args[3] as usize, args[4] as usize),
        SYSCALL_UMOUNT => sys_umount(args[0] as *const u8, args[1] as usize),
        SYSCALL_MOUNT => sys_mount(args[0] as *const u8, args[1] as *const u8, args[2] as *const u8, args[3] as usize, args[4] as *const u8),
        SYSCALL_STATFS => sys_statfs(args[0] as *const u8, args[1] as *mut crate::fs::Statfs),
        SYSCALL_FSTATFS => sys_fstatfs(args[0], args[1] as *mut crate::fs::Statfs),
        SYSCALL_TRUNCATE => sys_truncate(args[0] as *const u8, args[1] as isize),
        SYSCALL_FTRUNCATE => sys_ftruncate(args[0], args[1] as isize),
        SYSCALL_FALLOCATE => sys_fallocate(args[0], args[1], args[2] as isize, args[3] as isize),
        SYSCALL_FACCESSAT => sys_faccessat(args[0] as isize, args[1] as *const u8, args[2] as usize),
        SYSCALL_FACCESSAT2 => sys_faccessat2(args[0] as isize, args[1] as *const u8, args[2] as usize, args[3] as usize),
        SYSCALL_CHDIR => sys_chdir(args[0] as *const u8),
        SYSCALL_FCHDIR => sys_fchdir(args[0]),
        SYSCALL_CHROOT => sys_chroot(),
        SYSCALL_FCHMOD => sys_fchmod(args[0], args[1] as u32),
        SYSCALL_FCHMODAT => sys_fchmodat(args[0] as isize, args[1] as *const u8, args[2] as u32),
        SYSCALL_FCHOWNAT => sys_fchownat(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3] as u32, args[4] as u32),
        SYSCALL_FCHOWN => sys_fchown(args[0], args[1] as u32, args[2] as u32),
        SYSCALL_OPENAT => sys_open(args[0] as isize, args[1] as *const u8, args[2] as u32, args[3] as u32),
        SYSCALL_CLOSE => sys_close(args[0]),
        SYSCALL_PIPE => sys_pipe(args[0] as *mut u32, args[1] as usize),
        SYSCALL_GETDENTS => sys_getdents(args[0], args[1] as *mut u8, args[2] as u32),
        SYSCALL_LSEEK => sys_lseek(args[0], args[1] as isize, args[2] as u32),
        SYSCALL_READ => sys_read(args[0], args[1] as *const u8, args[2]),
        SYSCALL_WRITE => sys_write(args[0], args[1] as *const u8, args[2] as usize),
        SYSCALL_READV => sys_readv(args[0], args[1] as *const crate::fs::IoVec, args[2]),
        SYSCALL_PREAD64 => sys_pread64(args[0], args[1] as *mut u8, args[2], args[3] as isize),
        SYSCALL_WRITEV => sys_writev(args[0], args[1] as *const crate::fs::IoVec, args[2]),
        SYSCALL_PWRITE64 => sys_pwrite64(args[0], args[1] as *const u8, args[2], args[3] as isize),
        SYSCALL_PREADV => sys_preadv(args[0], args[1] as *const crate::fs::IoVec, args[2], args[3] as isize),
        SYSCALL_PWRITEV => sys_pwritev(args[0], args[1] as *const crate::fs::IoVec, args[2], args[3] as isize),
        SYSCALL_SENDFILE => sys_sendfile(args[0], args[1], args[2] as *mut isize, args[3] as usize),
        SYSCALL_PSELECT6 => sys_pselect6(args[0] as usize, args[1] as *mut u8, args[2] as *mut u8, args[3] as *mut u8, args[4] as *const crate::timer::TimeSpec, args[5] as *const u8),
        SYSCALL_SIGNALFD4 => sys_signalfd4(args[0], args[1] as *const u8, args[2], args[3]),
        SYSCALL_VMSPLICE => sys_vmsplice(),
        SYSCALL_SPLICE => sys_splice(),
        SYSCALL_TEE => sys_tee(),
        SYSCALL_TIMER_CREATE => sys_timer_create(args[0], args[1] as *const u8, args[2] as *mut u8),
        SYSCALL_TIMER_SETTIME => sys_timer_settime(args[0], args[1], args[2] as *const u8, args[3] as *mut u8),
        SYSCALL_TIMER_GETTIME => sys_timer_gettime(args[0], args[1] as *mut u8),
        SYSCALL_TIMER_GETOVERRUN => sys_timer_getoverrun(args[0]),
        SYSCALL_TIMER_DELETE => sys_timer_delete(args[0]),
        SYSCALL_PPOLL => sys_ppoll(args[0] as *mut crate::fs::PollFd, args[1] as usize, args[2] as *const crate::timer::TimeSpec, args[3] as *const u64),
        SYSCALL_READLINKAT => sys_readlinkat(args[0] as isize, args[1] as *const u8, args[2] as *mut u8, args[3] as usize),
        SYSCALL_FSTATAT => sys_fstatat(args[0] as isize, args[1] as *const u8, args[2] as *mut crate::fs::Stat, args[3] as u32),
        SYSCALL_FSTAT => sys_fstat(args[0], args[1] as *mut crate::fs::Stat),
        SYSCALL_SYNC => sys_sync(),
        SYSCALL_FSYNC => sys_fsync(args[0] as isize),
        SYSCALL_FDATASYNC => sys_fdatasync(args[0] as isize),
        SYSCALL_TIMERFD_CREATE => sys_timerfd_create(args[0], args[1]),
        SYSCALL_TIMERFD_SETTIME => sys_timerfd_settime(args[0], args[1], args[2] as *const u8, args[3] as *mut u8),
        SYSCALL_TIMERFD_GETTIME => sys_timerfd_gettime(args[0], args[1] as *mut u8),
        SYSCALL_UTIMENSAT => sys_utimensat(args[0] as isize, args[1] as *const u8, args[2] as *const crate::timer::TimeSpec, args[3] as u32),
        SYSCALL_ACCT => sys_acct(args[0] as *const u8),
        SYSCALL_CAPGET => sys_capget(args[0] as *mut u8, args[1] as *mut u8),
        SYSCALL_CAPSET => sys_capset(args[0] as *mut u8, args[1] as *mut u8),
        SYSCALL_PERSONALITY => sys_personality(args[0]),
        SYSCALL_EXIT => sys_exit(args[0] as i32),
        SYSCALL_EXIT_GROUP => sys_exit_group(args[0] as i32),
        SYSCALL_SET_TID_ADDRESS => sys_set_tid_address(args[0] as *mut i32),
        SYSCALL_FUTEX => sys_futex(args[0] as *mut u32, args[1] as usize, args[2] as u32, args[3] as *const u8, args[4] as *mut u32, args[5] as u32),
        SYSCALL_SET_ROBUST_LIST => sys_set_robust_list(args[0] as usize, args[1] as usize),
        SYSCALL_GET_ROBUST_LIST => sys_get_robust_list(args[0] as i32, args[1] as *mut usize, args[2] as *mut usize),
        SYSCALL_NANOSLEEP => sys_nanosleep(args[0] as *const crate::timer::TimeSpec, args[1] as *mut crate::timer::TimeSpec),
        SYSCALL_GETITIMER => sys_getitimer(args[0] as usize, args[1] as *mut u8),
        SYSCALL_SETITIMER => sys_setitimer(args[0] as usize, args[1] as *const u8, args[2] as *mut u8),
        SYSCALL_CLOCK_SETTIME => sys_clock_settime(args[0] as usize, args[1] as *const crate::timer::TimeSpec),
        SYSCALL_CLOCK_GETTIME => sys_clock_gettime(args[0] as usize, args[1] as *mut crate::timer::TimeSpec),
        SYSCALL_CLOCK_GETRES => sys_clock_getres(args[0], args[1] as *mut crate::timer::TimeSpec),
        SYSCALL_CLOCK_NANOSLEEP => sys_clock_nanosleep(args[0] as usize, args[1] as usize, args[2] as *const crate::timer::TimeSpec, args[3] as *mut crate::timer::TimeSpec),
        SYSCALL_CLOCK_ADJTIME => sys_clock_adjtime(args[0] as usize, args[1] as *mut u8),
        SYSCALL_SYSLOG => sys_syslog(args[0] as i32, args[1] as *const u8, args[2] as i32),
        SYSCALL_SCHED_SETPARAM => sys_sched_setparam(args[0], args[1] as *const crate::task::SchedParam),
        SYSCALL_SCHED_SETSCHEDULER => sys_sched_setscheduler(args[0], args[1], args[2] as *const crate::task::SchedParam),
        SYSCALL_SCHED_GETSCHEDULER => sys_sched_getscheduler(args[0]),
        SYSCALL_SCHED_GETPARAM => sys_sched_getparam(args[0], args[1] as *mut crate::task::SchedParam),
        SYSCALL_SCHED_SETAFFINITY => sys_sched_setaffinity(args[0] as usize, args[1] as usize, args[2] as *const u64),
        SYSCALL_SCHED_GETAFFINITY => sys_sched_getaffinity(args[0] as usize, args[1] as usize, args[2] as *mut u64),
        SYSCALL_YIELD => sys_yield(),
        SYSCALL_KILL => sys_kill(args[0] as i32, args[1] as u32),
        SYSCALL_TKILL => sys_tkill(args[0] as usize, args[1] as usize),
        SYSCALL_TGKILL => sys_tgkill(args[0] as usize, args[1] as usize, args[2] as usize),
        SYSCALL_SIGALTSTACK => sys_sigaltstack(args[0] as *const crate::task::Stack_t, args[1] as *mut crate::task::Stack_t),
        SYSCALL_RT_SIGSUSPEND => sys_rt_sigsuspend(args[0] as *const u64, args[1] as usize),
        SYSCALL_SIGACTION => sys_sigaction(args[0] as usize, args[1] as *const crate::task::SigAction, args[2] as *mut crate::task::SigAction, args[3]),
        SYSCALL_SIGPROCMASK => sys_sigprocmask(args[0] as i32, args[1] as *const u64, args[2] as *mut u64, args[3] as usize),
        SYSCALL_SIGTIMEDWAIT => sys_sigtimedwait(),
        SYSCALL_SIGRETURN => sys_sigreturn(),
        SYSCALL_SETPRIORITY => sys_setpriority(args[0] as isize, args[1] as isize, args[2] as isize),
        SYSCALL_GETPRIORITY => sys_getpriority(args[0] as isize, args[1]),
        SYSCALL_REBOOT => sys_reboot(args[0] as i32, args[1] as i32, args[2] as u32),
        SYSCALL_SETREGID => sys_setregid(args[0] as i32, args[1] as i32),
        SYSCALL_SETGID => sys_setgid(args[0] as i32),
        SYSCALL_SETREUID => sys_setreuid(args[0] as i32, args[1] as i32),
        SYSCALL_SETUID => sys_setuid(args[0] as i32),
        SYSCALL_SETRESUID => sys_setresuid(args[0] as i32, args[1] as i32, args[2] as i32),
        SYSCALL_GETRESUID => sys_getresuid(args[0] as *mut i32, args[1] as *mut i32, args[2] as *mut i32),
        SYSCALL_SETRESGID => sys_setresgid(args[0] as i32, args[1] as i32, args[2] as i32),
        SYSCALL_GETRESGID => sys_getresgid(args[0] as *mut i32, args[1] as *mut i32, args[2] as *mut i32),
        SYSCALL_SETFSUID => sys_setfsuid(args[0] as i32),
        SYSCALL_SETFSGID => sys_setfsgid(args[0] as i32),
        SYSCALL_SETPGID => sys_setpgid(args[0] as isize, args[1]),
        SYSCALL_GETPGID => sys_getpgid(args[0] as isize),
        SYSCALL_GETSID => sys_getsid(args[0] as isize),
        SYSCALL_SETSID => sys_setsid(),
        SYSCALL_GETGROUPS => sys_getgroups(args[0] as i32, args[1] as *mut u32),
        SYSCALL_SETGROUPS => sys_setgroups(args[0] as usize, args[1] as *const u32),
        SYSCALL_TIMES => sys_times(args[0] as *mut u8),
        SYSCALL_UNAME => sys_uname(args[0] as *mut u8),
        SYSCALL_SETHOSTNAME => sys_sethostname(args[0] as *const u8, args[1]),
        SYSCALL_SETDOMAINNAME => sys_setdomainname(args[0] as *const u8, args[1]),
        SYSCALL_SYSINFO => sys_sysinfo(args[0] as *mut u8),
        SYSCALL_MQ_OPEN => sys_mq_open(args[0] as *const u8, args[1] as i32, args[2] as u32, args[3] as *const crate::fs::MqAttr),
        SYSCALL_MQ_UNLINK => sys_mq_unlink(args[0] as *const u8),
        SYSCALL_MQ_TIMEDSEND => sys_mq_timedsend(args[0] as i32, args[1] as *const u8, args[2], args[3] as u32, args[4] as *const u8),
        SYSCALL_MQ_TIMEDRECEIVE => sys_mq_timedreceive(args[0] as i32, args[1] as *mut u8, args[2], args[3] as *mut u32, args[4] as *const u8),
        SYSCALL_MQ_NOTIFY => sys_mq_notify(args[0] as i32, args[1] as *const u8),
        SYSCALL_MSGGET => sys_msgget(args[0] as usize, args[1] as i32),
        SYSCALL_MSGCTL => sys_msgctl(args[0] as i32, args[1] as i32, args[2] as *mut u8),
        SYSCALL_MSGSND => sys_msgsnd(args[0] as i32, args[1] as *const u8, args[2], args[3] as i32),
        SYSCALL_MSGRCV => sys_msgrcv(args[0] as i32, args[1] as *mut u8, args[2], args[3] as i64, args[4] as i32),
        SYSCALL_SHMGET => sys_shmget(args[0] as usize, args[1] as usize, args[2] as u32),
        SYSCALL_SHMCTL => sys_shmctl(args[0] as usize, args[1] as u32, args[2] as *mut u8),
        SYSCALL_SHMAT => sys_shmat(args[0] as usize, args[1] as usize, args[2] as u32),
        SYSCALL_SHMDT => sys_shmdt(args[0] as usize),
        SYSCALL_GETTIMEOFDAY => sys_get_time(args[0] as *mut crate::timer::TimeVal, args[1]),
        SYSCALL_ADJTIMEX => sys_adjtimex(args[0] as *mut u8),
        SYSCALL_GETPID => sys_getpid(),
        SYSCALL_GETPPID => sys_getppid(),
        SYSCALL_GETUID => sys_getuid(),
        SYSCALL_GETEUID => sys_geteuid(),
        SYSCALL_GETGID => sys_getgid(),
        SYSCALL_GETEGID => sys_getegid(),
        SYSCALL_GETTID => sys_gettid(),
        SYSCALL_BRK => sys_brk(args[0]),
        SYSCALL_MUNMAP => sys_munmap(args[0], args[1]),
        SYSCALL_MREMAP => sys_mremap(args[0] as usize, args[1] as usize, args[2] as usize, args[3] as usize, args[4] as usize),
        SYSCALL_CLONE =>
        {
            #[cfg(target_arch = "riscv64")]
            {
                sys_clone(args[0], args[1], args[2], args[3], args[4])
            }
            #[cfg(target_arch = "loongarch64")]
            {
                sys_clone(args[0], args[1], args[2], args[4], args[3])
            }
        },
        SYSCALL_CLONE3 => sys_clone3(args[0] as *const u8, args[1]),
        SYSCALL_EXEC => sys_exec(args[0] as *const u8, args[1] as *const usize, args[2] as *const usize),
        SYSCALL_MMAP => sys_mmap(args[0], args[1], args[2], args[3] as isize, args[4] as isize, args[5] as usize),
        SYSCALL_FADVISE64 => sys_fadvise64(args[0], args[1] as isize, args[2] as isize, args[3]),
        SYSCALL_MPROTECT => sys_mprotect(args[0] as usize, args[1] as usize, args[2] as usize),
        SYSCALL_MSYNC => sys_msync(args[0] as usize, args[1] as usize, args[2] as usize),
        SYSCALL_MLOCK => sys_mlock(args[0] as usize, args[1] as usize),
        SYSCALL_MUNLOCK => sys_munlock(args[0] as usize, args[1] as usize),
        SYSCALL_MLOCKALL => sys_mlockall(args[0]),
        SYSCALL_MINCORE => sys_mincore(args[0] as usize, args[1] as usize, args[2] as *mut u8),
        SYSCALL_MADVISE => sys_madvise(args[0] as usize, args[1] as usize, args[2] as usize),
        SYSCALL_GET_MEMPOLICY => sys_get_mempolicy(args[0] as *mut i32, args[1] as *mut usize, args[2] as usize, args[3] as usize, args[4] as usize),
        SYSCALL_GETRUSAGE => sys_getrusage(args[0] as i32, args[1] as *mut u8),
        SYSCALL_GETRLIMIT => sys_getrlimit(args[0] as usize, args[1] as *mut crate::task::RLimit),
        SYSCALL_SETRLIMIT => sys_setrlimit(args[0] as usize, args[1] as *const crate::task::RLimit),
        SYSCALL_UMASK => sys_umask(args[0] as u32),
        SYSCALL_PRCTL => sys_prctl(args[0], args[1] as usize, args[2] as usize, args[3] as usize, args[4] as usize),
        SYSCALL_GETCPU => sys_getcpu(args[0] as *mut u32, args[1] as *mut u32),
        SYSCALL_WAITPID => sys_waitpid(args[0] as isize, args[1] as *mut i32, args[2]),
        SYSCALL_PRLIMIT64 => sys_prlimit64(args[0] as usize, args[1] as usize, args[2] as *const crate::task::RLimit, args[3] as *mut crate::task::RLimit),
        SYSCALL_FANOTIFY_INIT => sys_fanotify_init(args[0], args[1]),
        SYSCALL_FANOTIFY_MARK => sys_fanotify_mark(args[0] as isize, args[1], args[2] as u64, args[3] as isize, args[4] as *const u8),
        SYSCALL_NAME_TO_HANDLE_AT => sys_name_to_handle_at(args[0] as isize, args[1] as *const u8, args[2] as *mut u8, args[3] as *mut i32, args[4] as i32),
        SYSCALL_OPEN_BY_HANDLE_AT => sys_open_by_handle_at(args[0] as i32, args[1] as *const u8, args[2] as u32),
        SYSCALL_SOCKET => sys_socket(args[0], args[1], args[2]),
        SYSCALL_SOCKETPAIR => sys_socketpair(args[0], args[1], args[2], args[3] as *mut u32),
        SYSCALL_BIND => sys_bind(args[0], args[1] as *const u8, args[2]),
        SYSCALL_LISTEN => sys_listen(args[0], args[1]),
        SYSCALL_ACCEPT => sys_accept(args[0], args[1] as *mut u8, args[2] as *mut u32, 0),
        SYSCALL_CONNECT => sys_connect(args[0], args[1] as *const u8, args[2]),
        SYSCALL_SENDTO => sys_sendto(args[0], args[1] as *const u8, args[2], args[3] as i32, args[4] as *const crate::fs::SockAddrIn, args[5] as u32),
        SYSCALL_RECVFROM => sys_recvfrom(args[0], args[1] as *mut u8, args[2], args[3] as i32, args[4] as *mut crate::fs::SockAddrIn, args[5] as *mut u32),
        SYSCALL_ACCEPT4 => sys_accept(args[0], args[1] as *mut u8, args[2] as *mut u32, args[3]),
        SYSCALL_GETSOCKNAME => sys_getsockname(args[0], args[1] as *mut u8, args[2] as *mut u32),
        SYSCALL_GETPEERNAME => sys_getpeername(args[0], args[1] as *mut u8, args[2] as *mut u32),
        SYSCALL_SETSOCKOPT => sys_setsockopt(args[0], args[1], args[2], args[3] as *const u8, args[4] as u32),
        SYSCALL_GETSOCKOPT => sys_getsockopt(args[0], args[1], args[2], args[3] as *mut u32, args[4] as *mut u32),
        SYSCALL_SHUTDOWN => sys_shutdown(args[0], args[1]),
        SYSCALL_SENDMSG => sys_sendmsg(args[0], args[1] as *const crate::fs::MsgHdr, args[3] as i32),
        SYSCALL_RECVMSG => sys_recvmsg(args[0], args[1] as *mut crate::fs::MsgHdr, args[3] as i32),
        SYSCALL_READAHEAD => sys_readahead(args[0], args[1] as isize, args[2]),
        SYSCALL_GETRANDOM => sys_getrandom(args[0] as *mut u8, args[1] as usize, args[2] as u32),
        SYSCALL_ADD_KEY => sys_add_key(args[0] as *const u8, args[1] as *const u8, args[2] as *const u8, args[3], args[4] as i32),
        SYSCALL_REQUEST_KEY => sys_request_key(args[0] as *const u8, args[1] as *const u8, args[2] as *const u8, args[3] as i32),
        SYSCALL_KEYCTL => sys_keyctl(args[0] as i32, args[1] as usize, args[2] as usize, args[3] as usize, args[4] as usize),
        SYSCALL_MEMFD_CREATE => sys_memfd_create(args[0] as *const u8, args[1] as u32),
        SYSCALL_MEMBARRIER => sys_membarrier(args[0], args[1], args[2] as i32),
        SYSCALL_MLOCK2 => sys_mlock2(args[0] as usize, args[1] as usize, args[2]),
        SYSCALL_STATX => sys_statx(args[0] as isize, args[1] as *const u8,args[2] as u32, args[3] as u32, args[4] as *mut crate::fs::Statx),
        SYSCALL_RSEQ => sys_rseq(args[0] as *const u8, args[1] as u32, args[2] as i32, args[3] as u32),
        SYSCALL_BPF => sys_bpf(args[0], args[1] as *const u8, args[2] as u32),
        SYSCALL_USERFAULTFD => sys_userfaultfd(),
        SYSCALL_PERF_EVENT_OPEN => sys_perf_event_open(),
        SYSCALL_IO_URING_SETUP => sys_io_uring_setup(),
        SYSCALL_OPEN_TREE => sys_open_tree(),
        SYSCALL_FSOPEN => sys_fsopen(),
        SYSCALL_FSPICK => sys_fspick(),
        SYSCALL_PIDFD_OPEN => sys_pidfd_open(args[0], args[1]),
        SYSCALL_PIDFD_GETFD => sys_pidfd_getfd(args[0], args[1], args[2]),
        SYSCALL_PIDFD_SEND_SIGNAL => sys_pidfd_send_signal(args[0], args[1], args[2] as *const u8, args[3]),
        SYSCALL_SPAWN => sys_spawn(args[0] as *const u8),
        SYSCALL_THREAD_CREATE => sys_thread_create(args[0], args[1]),
        SYSCALL_WAITTID => sys_waittid(args[0]) as isize,
        SYSCALL_MUTEX_CREATE => sys_mutex_create(args[0] == 1),
        SYSCALL_MUTEX_LOCK => sys_mutex_lock(args[0]),
        SYSCALL_MUTEX_UNLOCK => sys_mutex_unlock(args[0]),
        SYSCALL_SEMAPHORE_CREATE => sys_semaphore_create(args[0]),
        SYSCALL_SEMAPHORE_UP => sys_semaphore_up(args[0]),
        SYSCALL_ENABLE_DEADLOCK_DETECT => sys_enable_deadlock_detect(args[0]),
        SYSCALL_SEMAPHORE_DOWN => sys_semaphore_down(args[0]),
        SYSCALL_CONDVAR_CREATE => sys_condvar_create(),
        SYSCALL_CONDVAR_SIGNAL => sys_condvar_signal(args[0]),
        SYSCALL_CONDVAR_WAIT => sys_condvar_wait(args[0], args[1]),
        _ => {
            let task = crate::task::current_task().unwrap();
            let task_inner = task.inner_exclusive_access();
            let cx = task_inner.get_trap_cx();
            #[cfg(target_arch = "riscv64")]
            error!(
                "[SYS_UNIMPL_CTX] tid={} sepc=0x{:x} sp=0x{:x} ra=0x{:x} tp=0x{:x} a0=0x{:x} a1=0x{:x} a2=0x{:x}",
                task.tid,
                cx.sepc,
                cx.x[2],
                cx.x[1],
                cx.x[4],
                cx.x[10],
                cx.x[11],
                cx.x[12],
            );
            #[cfg(target_arch = "loongarch64")]
            error!(
                "[SYS_UNIMPL_CTX] tid={} era=0x{:x} sp=0x{:x} ra=0x{:x} tp=0x{:x} a0=0x{:x} a1=0x{:x} a2=0x{:x}",
                task.tid,
                cx.era,
                cx.x[3],
                cx.x[1],
                cx.x[2],
                cx.x[4],
                cx.x[5],
                cx.x[6],
            );
            drop(task_inner);
            error!("[SYS_UNIMPL] Unsupported syscall_id: {}", syscall_id);
            -38 // ENOSYS
        }
    }
    ;
    if log::log_enabled!(log::Level::Info) {
        let p = crate::task::current_process();
        let pid = p.getpid();
        let name = p.inner_exclusive_access().name.clone();
        let tid = crate::task::current_task().unwrap().tid;
        if syscall_id != SYSCALL_YIELD &&
        syscall_id != SYSCALL_CLOCK_GETTIME &&
        syscall_id != SYSCALL_IOCTL && 
        syscall_id != SYSCALL_FUTEX &&
        syscall_id != SYSCALL_MPROTECT {
            info!("[syscall pid={pid} tid={tid} name={name}] id={syscall_id} a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} a4=0x{:x} a5=0x{:x} ret=0x{:x}",
                args[0], args[1], args[2], args[3], args[4], args[5], ret);
        }
    }
    ret
}

/// Analyse the path and return the absolute path
pub fn analyse_path(path: alloc::string::String, cwd: alloc::string::String) -> alloc::string::String {
    let mut components = alloc::vec::Vec::new();
    if !path.starts_with('/') {
        for part in cwd.split('/') {
            if !part.is_empty() {
                components.push(part);
            }
        }
    }
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                components.pop();
            }
            _ => {
                components.push(part);
            }
        }
    }
    if components.is_empty() {
        return alloc::string::String::from("/");
    }
    let result = components.join("/");
    alloc::string::String::from("/") + &result
}
/// 解析用户传入的 fd_set，在内核本地计算好最新的位图
fn fdset_check_local(fds_ptr: *mut u8, nfds: usize, set_bytes: usize, fd_count: usize, listen_read: bool) -> (usize, alloc::vec::Vec<u8>) {
    let binding = crate::task::current_process();
    let mut inner = binding.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(fds_ptr as *const u8, set_bytes, 0);
    let mut raw = alloc::vec::Vec::with_capacity(set_bytes);
    for buf in bufs {
        raw.extend_from_slice(buf);
    }
    drop(inner);
    let mut ready_count = 0;
    for fd in 0..nfds {
        let byte_idx = fd / 8;
        let bit_idx = fd % 8;
        if (raw[byte_idx] >> bit_idx) & 1 == 0 {
            continue;
        }
        let mut is_ready = false;
        if fd < fd_count {
            let process = crate::task::current_process();
            let inner = process.inner_exclusive_access();
            if let Some(file) = &inner.fd_table[fd] {
                if let Some(s) = file.as_any().downcast_ref::<crate::fs::Socket>() {
                    is_ready = if listen_read {
                        s.have_sth_to_read()
                    } else {
                        s.have_sth_to_write()
                    };
                } else if let Some(p) = file.as_any().downcast_ref::<crate::fs::Pipe>() {
                    is_ready = if listen_read {
                        p.have_sth_to_read()
                    } else {
                        p.have_sth_to_write()
                    };
                } else {
                    is_ready = true;
                }
            }
        }
        if is_ready {
            ready_count += 1;
        } else {
            raw[byte_idx] &= !(1u8 << bit_idx);
        }
    }
    (ready_count, raw)
}
/// 辅助上面那个
fn fdset_write_back(fds_ptr: *mut u8, raw_data: &[u8]) {
    if fds_ptr.is_null() { return; }
    let binding = crate::task::current_process();
    let mut inner = binding.inner_exclusive_access();
    let out_bufs = inner.memory_set.translated_byte_buffer(fds_ptr, raw_data.len(), 1);
    let mut offset = 0;
    for buf in out_bufs {
        let len = buf.len();
        buf.copy_from_slice(&raw_data[offset..offset + len]);
        offset += len;
    }
}
