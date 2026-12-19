//! 信号相关系统调用

use crate::task::{IDLE_PID, INIT_PID, ProcessControlBlock, RLIMIT_SIGPENDING, SIGSET_SIZE, SigAction, SignalFlags, TaskStatus, UContext, block_current_and_run_next_if_blocking, current_process, current_task, current_task_has_interrupting_signal, current_user_token, get_pid_list, is_rt_signal, pgid2processes, pid2process, tid2task, wakeup_task};
use crate::mm::{translated_ref, translated_refmut};
use crate::timer::{add_timer, get_time_us, remove_timer};
use crate::trap::TrapContext;
#[cfg(target_arch = "loongarch64")]
use crate::trap::restore_owned_user_ext_state;
use crate::syscall::errno::*;
use alloc::{sync::Arc, vec::Vec};

/// Set action for specified signal
pub fn sys_sigaction(signum: usize, act: *const SigAction, oldact: *mut SigAction, sigsetsize: usize) -> isize {
    info!("sys_sigaction: Process {} set signal action for signal {} act {} oldact {} sigsetsize {}", current_process().getpid(), signum, act as usize, oldact as usize, sigsetsize);
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    if sigsetsize != core::mem::size_of::<u64>() {
        return -EINVAL;
    }
    if signum == 0 || signum > 64 { return -EPERM; }
    if !oldact.is_null() {
        if inner.memory_set.translated_byte_buffer(oldact as *const u8, 1, 1).is_empty() {
            return -EFAULT;
        }
        *translated_refmut(token, oldact) = inner.signals_action[signum - 1];
    }
    if !act.is_null() {
        if inner.memory_set.translated_byte_buffer(act as *const u8, 1, 0).is_empty() {
            return -EFAULT;
        }
        let newact = *translated_ref(token, act);
        // SIGKILL and SIGSTOP cannot be caught
        if (signum == 9 || signum == 19) && newact.handler != 0 {
            return -EINVAL;
        }
        inner.signals_action[signum - 1] = newact;
    }
    0
}
/// Set proc signals mask
pub fn sys_sigprocmask(how: i32, set: *const u64, oldset: *mut u64, sigsetsize: usize) -> isize {
    info!("sys_sigprocmask: Process {} tid = {} set signal mask with how {} set {:#x} oldset {:#x} sigsetsize {}", current_process().getpid(), current_task().unwrap().tid, how, set as usize, oldset as usize, sigsetsize);
    let task = current_task().unwrap();
    let token = current_user_token();
    let process = current_process();
    if sigsetsize != core::mem::size_of::<u64>() {
        return -EINVAL;
    }
    if !oldset.is_null() {
        if process.inner_exclusive_access().memory_set.translated_byte_buffer(oldset as *const u8, sigsetsize, 1).is_empty() {
            return -EFAULT;
        }
    }
    let new_mask = if !set.is_null() {
        if process.inner_exclusive_access().memory_set.translated_byte_buffer(set as *const u8, sigsetsize, 0).is_empty() {
            return -EFAULT;
        }
        Some(SignalFlags::from_bits_truncate(*translated_ref(token, set as *const u64)))
    } else {
        None
    };
    let mut inner = task.inner_exclusive_access();
    if !oldset.is_null() {
        *translated_refmut(token, oldset) = inner.signals_mask.bits();
    }
    if let Some(new_mask) = new_mask {
        // 不在入口过滤，与 Linux 一致：内核在递送时通过 force_sig 无视 mask
        match how {
            0 => inner.signals_mask |= new_mask,
            1 => inner.signals_mask &= !new_mask,
            2 => inner.signals_mask = new_mask,
            _ => return -EINVAL,
        }
    }
    0
}
/// stab
pub fn sys_sigtimedwait() -> isize {
    trace!("sys_sigtimedwait: Process {} wait for signal with timeout (not implemented, return -1)", current_process().getpid());
    0
}
/// signal return
pub fn sys_sigreturn() -> isize {
    info!("sys_sigreturn: Process {} global tid {} return from signal handler", current_process().getpid(), current_task().unwrap().tid);
    let task = current_task().unwrap();
    let mut task_inner = task.inner_exclusive_access();
    // 栈式 pop：支持信号嵌套递送
    let saved_addr = match task_inner.saved_trap_cx_addrs.pop() {
        Some(addr) => addr,
        None => return -EFAULT,
    };
    let trap_cx_ppn = task_inner.trap_cx_ppn;
    drop(task_inner);
    let mut ucontext: UContext = unsafe { core::mem::zeroed() };
    let bufs = current_process().inner_exclusive_access().memory_set.translated_byte_buffer(saved_addr as *mut u8, core::mem::size_of::<UContext>(), 0);
    let mut offset = 0;
    let dst = &mut ucontext as *mut UContext as *mut u8;
    for buf in bufs.iter() {
        let len = buf.len();
        unsafe {
            core::slice::from_raw_parts_mut(dst.add(offset), len).copy_from_slice(buf);
        }
        offset += len;
    }
    let cx: &mut TrapContext = trap_cx_ppn.get_mut();
    #[cfg(target_arch = "riscv64")]
    {
        cx.sepc = ucontext.uc_mcontext.gregs.pc;
        cx.x[1]  = ucontext.uc_mcontext.gregs.ra;
        cx.x[2]  = ucontext.uc_mcontext.gregs.sp;
        cx.x[3]  = ucontext.uc_mcontext.gregs.gp;
        cx.x[4]  = ucontext.uc_mcontext.gregs.tp;
        cx.x[5]  = ucontext.uc_mcontext.gregs.t0;
        cx.x[6]  = ucontext.uc_mcontext.gregs.t1;
        cx.x[7]  = ucontext.uc_mcontext.gregs.t2;
        cx.x[8]  = ucontext.uc_mcontext.gregs.s0;
        cx.x[9]  = ucontext.uc_mcontext.gregs.s1;
        cx.x[10] = ucontext.uc_mcontext.gregs.a0;
        cx.x[11] = ucontext.uc_mcontext.gregs.a1;
        cx.x[12] = ucontext.uc_mcontext.gregs.a2;
        cx.x[13] = ucontext.uc_mcontext.gregs.a3;
        cx.x[14] = ucontext.uc_mcontext.gregs.a4;
        cx.x[15] = ucontext.uc_mcontext.gregs.a5;
        cx.x[16] = ucontext.uc_mcontext.gregs.a6;
        cx.x[17] = ucontext.uc_mcontext.gregs.a7;
        cx.x[18] = ucontext.uc_mcontext.gregs.s2;
        cx.x[19] = ucontext.uc_mcontext.gregs.s3;
        cx.x[20] = ucontext.uc_mcontext.gregs.s4;
        cx.x[21] = ucontext.uc_mcontext.gregs.s5;
        cx.x[22] = ucontext.uc_mcontext.gregs.s6;
        cx.x[23] = ucontext.uc_mcontext.gregs.s7;
        cx.x[24] = ucontext.uc_mcontext.gregs.s8;
        cx.x[25] = ucontext.uc_mcontext.gregs.s9;
        cx.x[26] = ucontext.uc_mcontext.gregs.s10;
        cx.x[27] = ucontext.uc_mcontext.gregs.s11;
        cx.x[28] = ucontext.uc_mcontext.gregs.t3;
        cx.x[29] = ucontext.uc_mcontext.gregs.t4;
        cx.x[30] = ucontext.uc_mcontext.gregs.t5;
        cx.x[31] = ucontext.uc_mcontext.gregs.t6;
    }
    #[cfg(target_arch = "loongarch64")]
    {
        cx.era  = ucontext.uc_mcontext.gregs.pc;
        cx.x[1]  = ucontext.uc_mcontext.gregs.ra;   // ra=r1
        cx.x[2]  = ucontext.uc_mcontext.gregs.tp;   // tp=r2
        cx.x[3]  = ucontext.uc_mcontext.gregs.sp;   // sp=r3
        cx.x[4]  = ucontext.uc_mcontext.gregs.a0;   // a0=r4
        cx.x[5]  = ucontext.uc_mcontext.gregs.a1;   // a1=r5
        cx.x[6]  = ucontext.uc_mcontext.gregs.a2;   // a2=r6
        cx.x[7]  = ucontext.uc_mcontext.gregs.a3;   // a3=r7
        cx.x[8]  = ucontext.uc_mcontext.gregs.a4;   // a4=r8
        cx.x[9]  = ucontext.uc_mcontext.gregs.a5;   // a5=r9
        cx.x[10] = ucontext.uc_mcontext.gregs.a6;   // a6=r10
        cx.x[11] = ucontext.uc_mcontext.gregs.a7;   // a7=r11
        cx.x[12] = ucontext.uc_mcontext.gregs.t0;   // t0=r12
        cx.x[13] = ucontext.uc_mcontext.gregs.t1;   // t1=r13
        cx.x[14] = ucontext.uc_mcontext.gregs.t2;   // t2=r14
        cx.x[15] = ucontext.uc_mcontext.gregs.t3;   // t3=r15
        cx.x[16] = ucontext.uc_mcontext.gregs.t4;   // t4=r16
        cx.x[17] = ucontext.uc_mcontext.gregs.t5;   // t5=r17
        cx.x[18] = ucontext.uc_mcontext.gregs.t6;   // t6=r18
        cx.x[19] = ucontext.uc_mcontext.gregs.t7;   // t7=r19
        cx.x[20] = ucontext.uc_mcontext.gregs.t8;   // t8=r20
        cx.x[21] = ucontext.uc_mcontext.gregs.u0;   // u0=r21
        cx.x[22] = ucontext.uc_mcontext.gregs.fp;   // fp=r22
        cx.x[23] = ucontext.uc_mcontext.gregs.s0;   // s0=r23
        cx.x[24] = ucontext.uc_mcontext.gregs.s1;   // s1=r24
        cx.x[25] = ucontext.uc_mcontext.gregs.s2;   // s2=r25
        cx.x[26] = ucontext.uc_mcontext.gregs.s3;   // s3=r26
        cx.x[27] = ucontext.uc_mcontext.gregs.s4;   // s4=r27
        cx.x[28] = ucontext.uc_mcontext.gregs.s5;   // s5=r28
        cx.x[29] = ucontext.uc_mcontext.gregs.s6;   // s6=r29
        cx.x[30] = ucontext.uc_mcontext.gregs.s7;   // s7=r30
        cx.x[31] = ucontext.uc_mcontext.gregs.s8;   // s8=r31
    }
    #[cfg(target_arch = "riscv64")]
    {
        cx.fpu_regs = ucontext.uc_mcontext.fpregs;
    }
    //这里有隐患，和官方布局不一致，但是先不改了吧
    #[cfg(target_arch = "loongarch64")]
    {
        cx.apply_ext_from_ucontext(
            ucontext.uc_mcontext.fpregs,
            ucontext.uc_mcontext.lsxregs,
        );
        restore_owned_user_ext_state(&task);
    }
    #[cfg(target_arch = "riscv64")]
    debug!(
        "[SIGRETURN] pid={} tid={} saved_addr=0x{:x} restore_sepc=0x{:x} restore_ra=0x{:x} restore_sp=0x{:x} restore_a0=0x{:x}",
        current_process().getpid(),
        task.tid,
        saved_addr,
        cx.sepc,
        cx.x[1],
        cx.x[2],
        cx.x[10],
    );
    #[cfg(target_arch = "loongarch64")]
    debug!(
        "[SIGRETURN] pid={} tid={} saved_addr=0x{:x} restore_era=0x{:x} restore_ra=0x{:x} restore_sp=0x{:x} restore_a0=0x{:x}",
        current_process().getpid(),
        task.tid,
        saved_addr,
        cx.era,
        cx.x[1],
        cx.x[3],
        cx.x[4],
    );
    // 从信号帧恢复掩码（pop 已在上面完成，无需再清零）
    let mut task_inner = task.inner_exclusive_access();
    // uc_sigmask is already Linux sigset_t / SignalFlags layout
    task_inner.signals_mask = SignalFlags::from_bits_truncate(ucontext.uc_sigmask.signals[0]);
    drop(task_inner);
    #[cfg(target_arch = "riscv64")]
    {
        cx.x[10] as isize
    }
    #[cfg(target_arch = "loongarch64")]
    {
        cx.x[4] as isize
    }
}
/// rt_sigsuspend：临时替换信号掩码并挂起等待信号
pub fn sys_rt_sigsuspend(unewset: *const u64, sigsetsize: usize) -> isize {
    trace!("sys_rt_sigsuspend: Process {} suspend", current_process().getpid());
    if sigsetsize != SIGSET_SIZE {
        return -EINVAL;
    }
    let task = current_task().unwrap();
    let token = current_user_token();
    let new_mask = if !unewset.is_null() {
        if current_process().inner_exclusive_access().memory_set.translated_byte_buffer(unewset as *const u8, sigsetsize, 1).is_empty() {
            return -EFAULT;
        }
        Some(SignalFlags::from_bits_truncate(*translated_ref(token, unewset)))
    } else {
        None
    };
    let mut inner = task.inner_exclusive_access();
    let old_mask = inner.signals_mask;
    inner.signals_mask = match new_mask {
        Some(m) => m & !(SignalFlags::SIGKILL | SignalFlags::SIGSTOP),
        None => SignalFlags::empty(),
    };
    drop(inner);
    loop {
        if current_task_has_interrupting_signal() {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.signals_mask = old_mask;
            return -EINTR;
        }
        {
            let mut task_inner = task.inner_exclusive_access();
            task_inner.task_status = TaskStatus::Blocking;
            task_inner.needs_enqueue = false;
        }
        add_timer(get_time_us() + 50_000, task.clone());
        block_current_and_run_next_if_blocking();
        remove_timer(task.clone());
    }
}
/// kill syscall
pub fn sys_kill(pid: i32, signal: u32) -> isize {
    trace!("sys_kill: Process {} kill pid {} with signal {}", current_process().getpid(), pid, signal);
    // 信号号合法范围 0～64
    if signal > 64 {
        return -EINVAL;
    }
    let flag = if signal != 0 {
        match SignalFlags::from_bits(1u64 << (signal as usize - 1)) {
            Some(f) => f,
            None => return -EINVAL,
        }
    } else {
        SignalFlags::empty()
    };

    let caller_pid = current_process().getpid();
    // init 不可向其发信号（含 signal==0 的权限探测）
    if pid == INIT_PID as i32 {
        return -EPERM;
    }

    // 按 pid 语义收集目标进程
    let targets: Vec<Arc<ProcessControlBlock>> = match pid {
        0 => {
            // pid=0：向调用者所在进程组发信号（不是 PID 0 的 idle）
            let pgid = current_process().inner_exclusive_access().pgid;
            match pgid2processes(pgid as usize) {
                Some(processes) => processes
                    .into_iter()
                    .filter(|p| {
                        let tpid = p.getpid();
                        // idle/init 不可杀
                        tpid != IDLE_PID && tpid != INIT_PID
                    })
                    .collect(),
                None => return -ESRCH,
            }
        }
        -1 => {
            // pid=-1：向所有进程广播，排除自身、idle、init
            get_pid_list()
                .into_iter()
                .filter(|&p| p != caller_pid && p != IDLE_PID && p != INIT_PID)
                .filter_map(|p| pid2process(p))
                .collect()
        }
        pid if pid < -1 => {
            // pid<-1：向进程组 -pid 发信号
            match pgid2processes((-pid) as usize) {
                Some(processes) => processes,
                None => return -ESRCH,
            }
        }
        _ => pid2process(pid as usize).into_iter().collect(),
    };
    if targets.is_empty() {
        return -ESRCH;
    }

    let from_cred = current_process().inner_exclusive_access().cred.clone();
    let mut unkill_count = 0;
    for process in &targets {
        let inner = process.inner_exclusive_access();
        let proc_uid = inner.cred.uid;
        let proc_euid = inner.cred.euid;
        drop(inner);
        if !from_cred.may_send_signal(proc_uid, proc_euid) {
            unkill_count += 1;
            continue;
        }
        // signal==0：空信号，仅探测权限，不递送
        if signal == 0 {
            continue;
        }
        let mut process_inner = process.inner_exclusive_access();
        if is_rt_signal(signal as usize)
            && process_inner.rt_queued_total() >= process_inner.rlimits[RLIMIT_SIGPENDING].rlim_cur as usize
        {
            if pid > 0 {
                return -EAGAIN;
            }
            continue;
        }
        process_inner.enqueue_signal(flag);
        let tasks: Vec<_> = process_inner.tasks.iter().filter_map(|t| t.clone()).collect();
        drop(process_inner);
        // 找一个倒霉线程处理信号
        let mut target_task = None;
        for task in &tasks {
            let task_inner = task.inner_exclusive_access();
            if (task_inner.signals_mask & flag).bits() == 0
                || flag == SignalFlags::SIGKILL
                || flag == SignalFlags::SIGSTOP
            {
                target_task = Some(task.clone());
                drop(task_inner);
                break;
            }
            drop(task_inner);
        }
        if let Some(task) = target_task {
            wakeup_task(task);
        }
    }
    // 至少一个目标成功 → 0；全部被权限拒绝 → EPERM
    if unkill_count == targets.len() {
        -EPERM
    } else {
        0
    }
}
/// tkill syscall：tid2task 查线程；找不到则按 pid 找进程并回退主线程
pub fn sys_tkill(tid: usize, signal: usize) -> isize {
    trace!("sys_tkill: Process {} tid {} send signal {} to tid {}", current_process().getpid(), current_task().unwrap().tid, signal, tid);
    if signal > 64 {
        return -EINVAL;
    }
    let flag = if signal != 0 {
        match SignalFlags::from_bits(1u64 << (signal - 1)) {
            Some(f) => f,
            None => return -EINVAL,
        }
    } else {
        SignalFlags::empty()
    };
    if tid == INIT_PID || tid == IDLE_PID {
        return -EPERM;
    }
    let (task, process) = if let Some(t) = tid2task(tid) {
        let p = match t.process.upgrade() {
            Some(p) => p,
            None => return -ESRCH,
        };
        (t, p)
    } else {
        let p = match pid2process(tid) {
            Some(p) => p,
            None => return -ESRCH,
        };
        let main = match p.inner_exclusive_access().tasks.get(0).and_then(|t| t.clone()) {
            Some(m) => m,
            None => return -ESRCH,
        };
        (main, p)
    };
    let target_pid = process.getpid();
    if target_pid == IDLE_PID || target_pid == INIT_PID {
        return -EPERM;
    }
    let inner = process.inner_exclusive_access();
    let proc_uid = inner.cred.uid;
    let proc_euid = inner.cred.euid;
    drop(inner);
    let from_cred = current_process().inner_exclusive_access().cred.clone();
    if !from_cred.may_send_signal(proc_uid, proc_euid) {
        return -EPERM;
    }
    if signal == 0 {
        return 0;
    }
    {
        let process_inner = process.inner_exclusive_access();
        if is_rt_signal(signal)
            && process_inner.rt_queued_total() >= process_inner.rlimits[RLIMIT_SIGPENDING].rlim_cur as usize
        {
            return -EAGAIN;
        }
    }
    let mut task_inner = task.inner_exclusive_access();
    task_inner.enqueue_signal(flag);
    drop(task_inner);
    wakeup_task(task);
    0
}
/// tgkill：先按 tgid 找进程；tid 找到则校验同属该线程组，否则回退主线程
pub fn sys_tgkill(tgid: usize, tid: usize, signal: usize) -> isize {
    trace!("sys_tgkill: Process {} send signal {} to process {} with tid {}", current_process().getpid(), signal, tgid, tid);
    if signal > 64 {
        return -EINVAL;
    }
    let flag = if signal != 0 {
        match SignalFlags::from_bits(1u64 << (signal - 1)) {
            Some(f) => f,
            None => return -EINVAL,
        }
    } else {
        SignalFlags::empty()
    };
    if tgid == INIT_PID || tgid == IDLE_PID {
        return -EPERM;
    }
    let process = match pid2process(tgid) {
        Some(p) => p,
        None => return -ESRCH,
    };
    let task = if let Some(t) = tid2task(tid) {
        let task_process = match t.process.upgrade() {
            Some(p) => p,
            None => return -ESRCH,
        };
        if task_process.inner_exclusive_access().tgid != tgid {
            return -EINVAL;
        }
        t
    } else {
        match process.inner_exclusive_access().tasks.get(0).and_then(|t| t.clone()) {
            Some(main) => main,
            None => return -ESRCH,
        }
    };
    let inner = process.inner_exclusive_access();
    let proc_uid = inner.cred.uid;
    let proc_euid = inner.cred.euid;
    drop(inner);
    let from_cred = current_process().inner_exclusive_access().cred.clone();
    if !from_cred.may_send_signal(proc_uid, proc_euid) {
        return -EPERM;
    }
    if signal == 0 {
        return 0;
    }
    // 实时信号按实例计数；普通信号只置 bit
    {
        let process_inner = process.inner_exclusive_access();
        if is_rt_signal(signal)
            && process_inner.rt_queued_total() >= process_inner.rlimits[RLIMIT_SIGPENDING].rlim_cur as usize
        {
            return -EAGAIN;
        }
        let mut task_inner = task.inner_exclusive_access();
        task_inner.enqueue_signal(flag);
        drop(task_inner);
        drop(process_inner);
    }
    wakeup_task(task);
    0
}
/// signalfd4 系统调用
pub fn sys_signalfd4(_fd: usize, _mask: *const u8, _sizemask: usize, flags: usize) -> isize {
    trace!("sys_signalfd4: flags {:#x}", flags);
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let new_fd =  match inner.alloc_fd() {
        Some(fd) => fd,
        None => return -EMFILE,
    };
    if flags & 0x80000 != 0 {
        inner.fd_flags[new_fd] |= 1;
    }
    if flags & 0x800 != 0 {
        inner.fd_flags[new_fd] |= 0x800;
    }
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(crate::fs::DummyFile::new_readonly()));
    new_fd as isize
}

/// sigaltstack — 设置/获取信号备用栈
pub fn sys_sigaltstack(ss: *const crate::task::Stack_t, old_ss: *mut crate::task::Stack_t) -> isize {
    info!("sys_sigaltstack: ss={:?} old_ss={:?}", ss as usize, old_ss as usize);
    if !old_ss.is_null() {
        let token = current_user_token();
        *translated_refmut(token, old_ss) = crate::task::Stack_t {
            ss_sp: 0,
            ss_flags: 2, // SS_DISABLE — 信号备用栈未启用
            ss_size: 0,
        };
    }
    0
}
