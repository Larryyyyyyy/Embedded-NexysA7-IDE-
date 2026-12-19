//! Timer related syscalls

use crate::board::clock_freq;
use crate::mm::{PageTable, VirtAddr, translated_ref, translated_refmut};
use crate::task::{CAP_SYS_TIME, PTime, TaskStatus, current_process, current_task, current_user_token};
use crate::timer::{NEXT_TIMER_ID, REALTIME_OFFSET, SYS_TIMERS, TIMERFD_FDS, TimeSpec, TimeVal, TimerInfo, TimerKind, add_timer, add_timer_kind, get_time, get_time_us, remove_timer_kind};
use crate::fs::TimerFd;
use crate::syscall::errno::*;

/// Get time with second and microsecond
pub fn sys_get_time(ts: *mut TimeVal, tz: usize) -> isize {
    trace!("sys_get_time: Process {} get time ts {} tz {}", current_process().getpid(), ts as usize, tz);
    if (tz as isize) < 0 {
        return -EFAULT;
    }
    let ticks = get_time();
    let freq = clock_freq();
    let time_val = TimeVal {
        sec: ticks / freq,
        usec: (ticks % freq) * 1_000_000 / freq,
    };
    if !ts.is_null() {
        {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(ts as *const u8, core::mem::size_of::<TimeVal>(), 1).is_empty() {
                return -EFAULT;
            }
        }
        *translated_refmut(current_user_token(), ts) = time_val;
    }
    0
}
/// clock_settime: 设置系统时钟（仅 REALTIME 可写）
pub fn sys_clock_settime(clk_id: usize, ts: *const TimeSpec) -> isize {
    trace!("sys_clock_settime: clk_id={}", clk_id);
    const CLOCK_REALTIME: usize = 0;
    if clk_id != CLOCK_REALTIME {
        return -EINVAL;
    }
    let process = current_process();
    let inner = process.inner_exclusive_access();
    if !inner.cred.capable(CAP_SYS_TIME) {
        return -EPERM;
    }
    drop(inner);
    if ts.is_null() {
        return -EFAULT;
    }
    let token = current_user_token();
    {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        if inner.memory_set.translated_byte_buffer(ts as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let spec = translated_ref(token, ts as *const TimeSpec);
    let now_tick = crate::timer::get_time();
    let freq = clock_freq();
    let target_tick = spec.sec * freq + spec.nsec * freq / 1_000_000_000;
    let offset = target_tick as i64 - now_tick as i64;
    let mut realtime = REALTIME_OFFSET.lock();
    *realtime = offset;
    0
}
/// Get time with second and nanosecond
pub fn sys_clock_gettime(clk_id: usize, ts: *mut TimeSpec) -> isize {
    trace!("sys_clock_gettime: Process {} get time with clock id {}", current_process().getpid(), clk_id);
    // 支持的时钟: REALTIME=0, MONOTONIC=1, MONOTONIC_RAW=4,
    // REALTIME_COARSE=5, MONOTONIC_COARSE=6, BOOTTIME=7
    // 不支持的时钟返回 EINVAL
    let supported = match clk_id {
        0 | 1 | 4 | 5 | 6 | 7 => true,
        _ => false,
    };
    if !supported {
        return if clk_id <= 10 { -EINVAL } else { -EINVAL };
    }
    let freq = clock_freq();
    let mut ticks = get_time() as i64;
    if clk_id == 0 {
        let realtime = REALTIME_OFFSET.lock();
        ticks += realtime.abs() * freq as i64;
    }
    let ticks = if ticks < 0 { 0 } else { ticks as usize };
    let time_spec = TimeSpec {
        sec: ticks / freq,
        nsec: (ticks % freq) * 1_000_000_000 / freq,
    };
    {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        if inner.memory_set.translated_byte_buffer(ts as *const u8, core::mem::size_of::<TimeSpec>(), 1).is_empty() {
            return -EFAULT;
        }
    }
    *translated_refmut(current_user_token(), ts) = time_spec;
    0
}
/// Get time resolution
pub fn sys_clock_getres(clk_id: usize, res_ptr: *mut TimeSpec) -> isize{
    trace!("sys_clock_getres: Process {} get time resolution with clock id {}", current_process().getpid(), clk_id);
    // 合法时钟 ID: REALTIME=0, MONOTONIC=1, PROCESS_CPUTIME_ID=2,
    //   THREAD_CPUTIME_ID=3, MONOTONIC_RAW=4, REALTIME_COARSE=5,
    //   MONOTONIC_COARSE=6, BOOTTIME=7, REALTIME_ALARM=8, BOOTTIME_ALARM=9
    if clk_id > 10 {
        return -EINVAL;
    }
    // res_ptr 为 NULL 时仍返回成功，仅不写入结果
    if !res_ptr.is_null() {
        let time_spec = TimeSpec {
            sec: 0,
            nsec: 1000, // 微秒级精度（实际 tick 为 80ns @ 12.5MHz）
        };
        {
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if inner.memory_set.translated_byte_buffer(res_ptr as *const u8, core::mem::size_of::<TimeSpec>(), 1).is_empty() {
                return -EFAULT;
            }
        }
        *translated_refmut(current_user_token(), res_ptr) = time_spec;
    }
    0
}
/// nanosleep syscall
pub fn sys_nanosleep(rqtp: *const TimeSpec, rmtp: *mut TimeSpec) -> isize {
    trace!("sys_nanosleep: Process {} sleep rqtp {} rmtp {}", current_process().getpid(), rqtp as usize, rmtp as usize);
    let token = current_user_token();
    {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        if inner.memory_set.translated_byte_buffer(rqtp as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let ts = translated_ref(token, rqtp);
    if (ts.sec as isize) < 0 || (ts.nsec as isize) < 0 || ts.nsec >= 1_000_000_000 {
        return -EINVAL;
    }
    let us = ts.sec * 1_000_000 + ts.nsec / 1_000;
    let expire_us = get_time_us() + us;
    let task = current_task().unwrap();
    {
        let mut task_inner = task.inner_exclusive_access();
        task_inner.task_status = TaskStatus::Blocking;
        task_inner.needs_enqueue = false;
    }
    add_timer(expire_us, task);
    crate::task::block_current_and_run_next_if_blocking();
    0
}
/// clock_nanosleep：支持 CLOCK_REALTIME(0) 和 CLOCK_MONOTONIC(1)
pub fn sys_clock_nanosleep(clock_id: usize, flags: usize, rqtp: *const TimeSpec, rmtp: *mut TimeSpec) -> isize {
    trace!("sys_clock_nanosleep: Process {} sleep, clock_id = {}, flags = {}, rqtp = {}, rmtp = {}", current_process().getpid(), clock_id, flags, rqtp as usize, rmtp as usize);
    const TIMER_ABSTIME: usize = 1;
    const CLOCK_REALTIME: usize = 0;
    const CLOCK_MONOTONIC: usize = 1;
    if rqtp.is_null() { return -EFAULT; }
    if clock_id != CLOCK_REALTIME && clock_id != CLOCK_MONOTONIC {
        return -EINVAL;
    }
    let token = current_user_token();
    {
        let process = current_process();
        let mut inner = process.inner_exclusive_access();
        if inner.memory_set.translated_byte_buffer(rqtp as *const u8, core::mem::size_of::<TimeSpec>(), 0).is_empty() {
            return -EFAULT;
        }
    }
    let ts = translated_ref(token, rqtp);
    if (ts.sec as isize) < 0 || (ts.nsec as isize) < 0 || ts.nsec >= 1_000_000_000 {
        return -EINVAL;
    }
    let req_us = match ts.sec.checked_mul(1_000_000)
        .and_then(|v| v.checked_add(ts.nsec / 1_000)) {
        Some(v) => v,
        None => return -EINVAL,
    };
    // CLOCK_MONOTONIC：直接使用单调时钟，无需 REALTIME 偏移
    let now_mono_us = get_time_us();
    let expire_us = if flags & TIMER_ABSTIME != 0 {
        if clock_id == CLOCK_MONOTONIC {
            // 绝对单调时间，直接比较
            if req_us <= now_mono_us { return 0; }
            req_us
        } else {
            // CLOCK_REALTIME 绝对时间：转换为单调时间
            let now_realtime = {
                let realtime = REALTIME_OFFSET.lock();
                (realtime.abs() as usize * 1_000_000) + now_mono_us
            };
            if req_us <= now_realtime { return 0; }
            let realtime = REALTIME_OFFSET.lock();
            req_us - (realtime.abs() as usize * 1_000_000)
        }
    } else {
        // 相对时间
        match now_mono_us.checked_add(req_us) {
            Some(v) => v,
            None => return -EINVAL,
        }
    };
    let task = current_task().unwrap();
    {
        let mut task_inner = task.inner_exclusive_access();
        task_inner.task_status = TaskStatus::Blocking;
        task_inner.needs_enqueue = false;
    }
    add_timer(expire_us, task.clone());
    crate::task::block_current_and_run_next_if_blocking();
    if task.has_pending_signals() {
        if !rmtp.is_null() {
            let now = get_time_us();
            let remaining_us = if expire_us > now { expire_us - now } else { 0 };
            let ts = TimeSpec {
                sec: remaining_us / 1_000_000,
                nsec: (remaining_us % 1_000_000) * 1000
            };
            *translated_refmut(token, rmtp) = ts;
        }
        return -EINTR;
    }
    0
}
/// Get time current process
pub fn sys_times(buf: *mut u8) -> isize {
    trace!("sys_times: Process {} get times", current_process().getpid());
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let user_buf = inner.memory_set.translated_byte_buffer(buf, 32, 0);
    let ptime = &PTime {
        utime: inner.utime,
        stime: inner.stime,
        cutime: inner.cutime,
        cstime: inner.cstime,
    };
    let ptime_ptr = ptime as *const _ as *const u8;
    for (idx, byte) in user_buf.into_iter().enumerate() {
        unsafe {
            byte.copy_from_slice(core::slice::from_raw_parts(ptime_ptr.wrapping_byte_add(idx), byte.len()));
        }
    }
    buf as isize
}
/// getitimer：获取进程间隔计时器
pub fn sys_getitimer(which: usize, curr_value: *mut u8) -> isize {
    trace!("sys_getitimer: Process {} which {} curr_value {}", current_process().getpid(), which, curr_value as usize);
    if curr_value.is_null() || which > 2 {
        return -EINVAL;
    }
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    let (ival_sec, ival_usec, val_sec, val_usec, start_us) = inner.itimers[which];
    let (rem_sec, rem_usec) = if val_sec == 0 && val_usec == 0 {
        (0, 0) // 计时器未启动
    } else {
        let now_us = crate::timer::get_time_us() as u64;
        let elapsed_us = if start_us > 0 && now_us > start_us { now_us - start_us } else { 0 };
        let total_us = (val_sec as u64) * 1_000_000 + (val_usec as u64);
        if elapsed_us >= total_us {
            (0, 0) // 已到期
        } else {
            let rem_us = total_us - elapsed_us;
            ((rem_us / 1_000_000) as i64, (rem_us % 1_000_000) as i64)
        }
    };
    // 写入 itimerval struct (32 bytes) 到用户空间
    let mut bufs = inner.memory_set.translated_byte_buffer(curr_value, 32, 1);
    if bufs.is_empty() { return -EFAULT;}
    let bytes: &mut [u8] = bufs[0];
    bytes[0..8].copy_from_slice(&ival_sec.to_ne_bytes());
    bytes[8..16].copy_from_slice(&ival_usec.to_ne_bytes());
    bytes[16..24].copy_from_slice(&rem_sec.to_ne_bytes());
    bytes[24..32].copy_from_slice(&rem_usec.to_ne_bytes());
    0
}

/// setitimer：设置进程间隔计时器
pub fn sys_setitimer(which: usize, new_value: *const u8, old_value: *mut u8) -> isize {
    trace!("sys_setitimer: Process {} which {}, new_value {}, old_value {}", current_process().getpid(), which, new_value as usize, old_value as usize);
    if new_value.is_null() || which > 2 {
        return -EINVAL;
    }
    let token = current_user_token();
    let process = current_process();
    let mut inner = process.inner_exclusive_access();
    // 先读取旧值并写入 old_value
    if !old_value.is_null() {
        if inner.memory_set.translated_byte_buffer(old_value, core::mem::size_of::<TimeVal>() * 2, 1).is_empty() {
            return -EFAULT;
        }
        let (ival_sec, ival_usec, val_sec, val_usec, start_us) = inner.itimers[which];
        let (rem_sec, rem_usec) = if val_sec == 0 && val_usec == 0 {
            (0, 0)
        } else {
            let now_us = crate::timer::get_time_us() as u64;
            let elapsed_us = if start_us > 0 && now_us > start_us { now_us - start_us } else { 0 };
            let total_us = (val_sec as u64) * 1_000_000 + (val_usec as u64);
            if elapsed_us >= total_us {
                (0, 0)
            } else {
                let rem_us = total_us - elapsed_us;
                ((rem_us / 1_000_000) as i64, (rem_us % 1_000_000) as i64)
            }
        };
        let a = TimeVal { sec: ival_sec as usize, usec: ival_usec as usize };
        let b = TimeVal { sec: rem_sec as usize, usec: rem_usec as usize };
        *translated_refmut(token, old_value as *mut TimeVal) = a;
        *translated_refmut(token, (old_value as usize + 16) as *mut TimeVal) = b;
    }
    // 读取新值
    if inner.memory_set.translated_byte_buffer(new_value, core::mem::size_of::<TimeVal>() * 2, 0).is_empty() {
        return -EFAULT;
    }
    let c = translated_ref(token, new_value as *const TimeVal);
    let ival_sec = c.sec as i64;
    let ival_usec = c.usec as i64;
    let d = translated_ref(token, (new_value as usize + 16) as *const TimeVal);
    let val_sec = d.sec as i64;
    let val_usec = d.usec as i64;
    let now_us = get_time_us() as u64;
    // 存储新计时器状态
    inner.itimers[which] = if val_sec > 0 || val_usec > 0 {
        (ival_sec, ival_usec, val_sec, val_usec, now_us)
    } else {
        (0, 0, 0, 0, 0) // 取消计时器
    };
    // 如果是 ITIMER_REAL 且设置了计时，注册定时器，注意毙了旧定时器
    if let Some(task) = crate::task::current_task() {
        let kind = match which {
            0 => TimerKind::ITimerReal,
            1 => TimerKind::ITimerVirtual,
            2 => TimerKind::ITimerProf,
            _ => unreachable!(),
        };
        remove_timer_kind(task.clone(), kind);
        if val_sec > 0 || val_usec > 0 {
            let expire_us = now_us + (val_sec as u64) * 1_000_000 + (val_usec as u64);
            add_timer_kind(expire_us as usize, task, kind);
        }
    }
    drop(inner);
    0
}
/// adjtimex 系统调用（171）：调整/读取时钟参数
/// 检查 mode 字段合法性，非法 mode 返回 EINVAL
pub fn sys_adjtimex(txc: *mut u8) -> isize {
    trace!("sys_adjtimex: Process {} txc {}", current_process().getpid(), txc as usize);
    if txc.is_null() {
        return -EFAULT;
    }
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    // 读取 txc.modes 字段（offset 0，u32）
    let bufs = inner.memory_set.translated_byte_buffer(txc, 4, 0);
    drop(inner);
    if bufs.is_empty() {
        return -EFAULT;
    }
    let modes = u32::from_ne_bytes([bufs[0][0], bufs[0][1], bufs[0][2], bufs[0][3]]);
    // 简易内核不实现 adjtimex 调整功能
    // modes=0 表示只读取当前状态，合法；非零 modes 表示尝试调整
    if modes != 0 {
        let cred = current_process().inner_exclusive_access().cred.clone();
        if !cred.capable(CAP_SYS_TIME) {
            return -EPERM; // EPERM: 无权调整时钟
        }
        return -EINVAL; // 有 cap 但操作不支持
    }
    // 填充 timex 结构体返回当前时钟状态（全零）
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    let out_bufs = inner.memory_set.translated_byte_buffer(txc, 208, 1);
    for b in out_bufs { b.fill(0); }
    0
}
/// clock_adjtime 系统调用：调整/读取时钟参数
/// 简易内核不做实际时钟调整，返回当前状态
pub fn sys_clock_adjtime(_clk_id: usize, txc: *mut u8) -> isize {
    trace!("sys_clock_adjtime: Process {} clkid {} txc {}", current_process().getpid(), _clk_id, txc as usize);
    if txc.is_null() {
        return -EFAULT;
    }
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    // 读取 txc.modes 字段（offset 0，u32）
    let bufs = inner.memory_set.translated_byte_buffer(txc, 4, 0);
    if bufs.is_empty() {
        return -EFAULT;
    }
    let modes = u32::from_ne_bytes([bufs[0][0], bufs[0][1], bufs[0][2], bufs[0][3]]);
    drop(inner);
    if modes != 0 {
        let cred = current_process().inner_exclusive_access().cred.clone();
        if !cred.capable(CAP_SYS_TIME) {
            return -EPERM; // EPERM
        }
        // 有 CAP_SYS_TIME 允许调整（模拟成功，不实际修改时钟）
    }
    // 填充 timex 结构体返回当前时钟状态
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    let out_bufs = inner.memory_set.translated_byte_buffer(txc, 208, 1);
    for b in out_bufs { b.fill(0); }
    0
}
/// timer_create 系统调用
/// timer_create(clockid, evp, timerid)
pub fn sys_timer_create(clockid: usize, evp: *const u8, timerid: *mut u8) -> isize {
    trace!("sys_timer_create: clockid {}", clockid);
    const REALTIME: usize = 0;
    const MONOTONIC: usize = 1;
    const CPUTIME: usize = 2;
    const THREAD_CPUTIME: usize = 3;
    const BOOTTIME: usize = 7;
    const REALTIME_ALARM: usize = 8;
    const BOOTTIME_ALARM: usize = 9;
    // 校验 clockid
    match clockid {
        REALTIME | MONOTONIC | CPUTIME | THREAD_CPUTIME | BOOTTIME | REALTIME_ALARM | BOOTTIME_ALARM => {}
        _ => return -EINVAL,
    }
    // 校验 timerid 指针可写
    if timerid.is_null() {
        return -EFAULT;
    }
    {
        let page_table = PageTable::from_token(current_user_token());
        match page_table.translate(VirtAddr::from(timerid as usize).floor()) {
            Some(pte) if pte.is_valid() && pte.writable() => {}
            _ => return -EFAULT,
        }
    }
    // 校验 evp (sigevent)：NULL 表示默认(SIGEV_SIGNAL + SIGALRM)，非 NULL 需校验可读
    if !evp.is_null() {
        let page_table = PageTable::from_token(current_user_token());
        match page_table.translate(VirtAddr::from(evp as usize).floor()) {
            Some(pte) if pte.is_valid() => {}
            _ => return -EFAULT,
        }
    }
    let mut timers = SYS_TIMERS.lock();
    let mut id = NEXT_TIMER_ID.lock();
    if *id == 0 {
        *id = 1; // 避免 timer_id 为 0（某些实现视为无效）
    }
    let timer_id = *id;
    *id += 1;
    timers.insert(timer_id, TimerInfo { itimerspec: [0u8; 32] });
    *translated_refmut(current_user_token(), timerid as *mut usize) = timer_id;
    0
}
/// timer_delete 系统调用
pub fn sys_timer_delete(timerid: usize) -> isize {
    trace!("sys_timer_delete: timerid {}", timerid);
    let mut timers = SYS_TIMERS.lock();
    if !timers.contains_key(&timerid) {
        return -EINVAL;
    }
    timers.remove(&timerid);
    0
}
/// timer_settime 系统调用
/// timer_settime(timerid, flags, new_value, old_value)
pub fn sys_timer_settime(timerid: usize, flags: usize, new_value: *const u8, old_value: *mut u8) -> isize {
    trace!("sys_timer_settime: timerid {}, flags {}", timerid, flags);
    let mut timers = SYS_TIMERS.lock();
    if !timers.contains_key(&timerid) {
        return -EINVAL;
    }
    // NULL new_value → EINVAL
    if new_value.is_null() {
        return -EINVAL;
    }
    // 校验 new_value 可读完整 32 字节 itimerspec
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    let new_bufs = inner.memory_set.translated_byte_buffer(new_value, 32, 0);
    let total_read: usize = new_bufs.iter().map(|b| b.len()).sum();
    if total_read < 32 {
        return -EFAULT;
    }
    // 读取 itimerspec 并校验 tv_nsec 范围
    let mut raw = [0u8; 32];
    let mut off = 0;
    for buf in &new_bufs {
        let len = buf.len();
        raw[off..off + len].copy_from_slice(buf);
        off += len;
    }
    // tv_nsec 必须在 [0, 999999999]
    let it_interval_nsec = i64::from_ne_bytes(raw[8..16].try_into().unwrap());
    let it_value_nsec = i64::from_ne_bytes(raw[24..32].try_into().unwrap());
    if it_interval_nsec < 0 || it_interval_nsec > 999999999
        || it_value_nsec < 0 || it_value_nsec > 999999999
    {
        return -EINVAL;
    }
    // 校验 old_value 可写（如果非 NULL）
    if !old_value.is_null() {
        let old_bufs = inner.memory_set.translated_byte_buffer(old_value, 32, 1);
        let total_old: usize = old_bufs.iter().map(|b| b.len()).sum();
        if total_old < 32 {
            return -EFAULT;
        }
        // 写回旧的 itimerspec
        let info = timers.get(&timerid).unwrap();
        let mut off = 0;
        for buf in old_bufs {
            let len = buf.len();
            buf.copy_from_slice(&info.itimerspec[off..off + len]);
            off += len;
        }
    }
    // 存储新的 itimerspec
    timers.get_mut(&timerid).unwrap().itimerspec = raw;
    0
}
/// timer_gettime 系统调用
/// timer_gettime(timerid, curr_value)
pub fn sys_timer_gettime(timerid: usize, curr_value: *mut u8) -> isize {
    trace!("sys_timer_gettime: timerid {}", timerid);
    let timers = SYS_TIMERS.lock();
    if !timers.contains_key(&timerid) {
        return -EINVAL;
    }
    if curr_value.is_null() {
        return -EFAULT;
    }
    let binding = current_process();
    let mut inner = binding.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(curr_value, 32, 1);
    let total: usize = bufs.iter().map(|b| b.len()).sum();
    if total < 32 {
        return -EFAULT;
    }
    // 写入存储的 itimerspec
    let info = timers.get(&timerid).unwrap();
    let mut off = 0;
    for buf in bufs {
        let len = buf.len();
        buf.copy_from_slice(&info.itimerspec[off..off + len]);
        off += len;
    }
    0
}
/// timer_getoverrun 系统调用
/// timer_getoverrun(timerid)
pub fn sys_timer_getoverrun(timerid: usize) -> isize {
    trace!("sys_timer_getoverrun: timerid {}", timerid);
    let timers = SYS_TIMERS.lock();
    if !timers.contains_key(&timerid) {
        return -EINVAL;
    }
    0
}
/// timerfd_create 系统调用
pub fn sys_timerfd_create(clockid: usize, flags: usize) -> isize {
    trace!("sys_timerfd_create: clockid {}, flags {:#x}", clockid, flags);
    // 校验 clockid：只允许 REALTIME/MONOTONIC/BOOTTIME 及其 ALARM 变体
    match clockid {
        0 | 1 | 7 | 8 | 9 => {} // CLOCK_REALTIME / MONOTONIC / BOOTTIME / REALTIME_ALARM / BOOTTIME_ALARM
        _ => return -EINVAL, // EINVAL
    }
    // 校验 flags：只允许 TFD_CLOEXEC(0x80000) 和 TFD_NONBLOCK(0x800)
    if flags & !(0x80000 | 0x800) != 0 {
        return -EINVAL;
    }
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
    // 使用真正的 TimerFd 替代 DummyFile
    inner.fd_table[new_fd] = Some(alloc::sync::Arc::new(TimerFd::new()));
    let mut timerfd_fds = TIMERFD_FDS.lock();
    timerfd_fds.insert(new_fd);
    new_fd as isize
}
/// timerfd_settime 系统调用：真正注册内核定时器
pub fn sys_timerfd_settime(fd: usize, flags: usize, new_value: *const u8, _old_value: *mut u8) -> isize {
    trace!("sys_timerfd_settime: fd {}, flags {}", fd, flags);
    const TFD_TIMER_ABSTIME: usize = 1;

    if new_value.is_null() {
        return -EFAULT;
    }

    // 校验 new_value 可读
    {
        let page_table = PageTable::from_token(current_user_token());
        match page_table.translate(VirtAddr::from(new_value as usize).floor()) {
            Some(pte) if pte.is_valid() => {}
            _ => return -EFAULT,
        }
    }

    // 读取 itimerspec（32 字节): it_interval(16) + it_value(16)
    let process = current_process();
    let raw = {
        let mut inner = process.inner_exclusive_access();
        let bufs = inner.memory_set.translated_byte_buffer(new_value, 32, 0);
        let mut raw = [0u8; 32];
        let mut off = 0;
        for buf in &bufs {
            let len = buf.len();
            if off + len > 32 { break; }
            raw[off..off + len].copy_from_slice(buf);
            off += len;
        }
        if off < 32 { return -EFAULT; }
        raw
    };

    // 解析 itimerspec
    let it_interval_sec = i64::from_ne_bytes(raw[0..8].try_into().unwrap());
    let it_interval_nsec = i64::from_ne_bytes(raw[8..16].try_into().unwrap());
    let it_value_sec = i64::from_ne_bytes(raw[16..24].try_into().unwrap());
    let it_value_nsec = i64::from_ne_bytes(raw[24..32].try_into().unwrap());

    if it_interval_nsec < 0 || it_interval_nsec > 999999999
        || it_value_nsec < 0 || it_value_nsec > 999999999
    {
        return -EINVAL;
    }

    // 计算到期时间和间隔（微秒）
    let interval_us = if it_interval_sec == 0 && it_interval_nsec == 0 {
        0
    } else {
        (it_interval_sec as usize) * 1_000_000 + (it_interval_nsec as usize / 1_000)
    };
    let value_us = (it_value_sec as usize) * 1_000_000 + (it_value_nsec as usize / 1_000);

    // 获取 TimerFd 引用并更新状态
    let timerfd_ref = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        let file = inner.fd_table[fd].clone().unwrap();
        drop(inner);
        // 检查是否是 timerfd（不通过全局集合，直接 downcast）
        match file.as_any().downcast_ref::<TimerFd>() {
            Some(_) => {}
            None => return -EINVAL,
        }
        file
    };
    let timerfd = timerfd_ref.as_any().downcast_ref::<TimerFd>().unwrap();

    if value_us == 0 && interval_us == 0 {
        // 解除定时器
        *timerfd.deadline_us.lock() = 0;
        *timerfd.interval_us.lock() = 0;
        *timerfd.count.lock() = 0;
        let task = current_task().unwrap();
        remove_timer_kind(task, TimerKind::TimerFd);
        return 0;
    }

    let now_us = get_time_us();
    let expire_us = if flags & TFD_TIMER_ABSTIME != 0 {
        // 绝对时间：直接使用（假设用户态用的是 CLOCK_MONOTONIC）
        value_us
    } else {
        now_us + value_us
    };

    // 更新 TimerFd 状态
    *timerfd.deadline_us.lock() = expire_us;
    *timerfd.interval_us.lock() = interval_us;
    *timerfd.count.lock() = 0;

    // 注册内核定时器，到期时唤醒当前任务
    let task = current_task().unwrap();
    remove_timer_kind(task.clone(), TimerKind::TimerFd);
    add_timer_kind(expire_us, task, TimerKind::TimerFd);

    0
}
/// timerfd_gettime 系统调用：返回定时器剩余时间
pub fn sys_timerfd_gettime(fd: usize, curr_value: *mut u8) -> isize {
    trace!("sys_timerfd_gettime: fd {}", fd);

    if curr_value.is_null() {
        return -EFAULT;
    }

    // 校验可写
    {
        let page_table = PageTable::from_token(current_user_token());
        match page_table.translate(VirtAddr::from(curr_value as usize).floor()) {
            Some(pte) if pte.is_valid() && pte.writable() => {}
            _ => return -EFAULT,
        }
    }

    // 获取 TimerFd 状态
    let process = current_process();
    let (is_timerfd, deadline, interval) = {
        let inner = process.inner_exclusive_access();
        if fd >= inner.fd_table.len() || inner.fd_table[fd].is_none() {
            return -EBADF;
        }
        let file = inner.fd_table[fd].clone().unwrap();
        drop(inner);
        match file.as_any().downcast_ref::<TimerFd>() {
            Some(t) => {
                let d = *t.deadline_us.lock();
                let i = *t.interval_us.lock();
                (true, d, i)
            }
            None => (false, 0, 0),
        }
    };

    if !is_timerfd {
        return -EINVAL;
    }

    // 构造 itimerspec：it_interval(16) + it_value(16)
    let interval_sec = (interval / 1_000_000) as i64;
    let interval_nsec = ((interval % 1_000_000) * 1_000) as i64;

    let (value_sec, value_nsec) = if deadline == 0 {
        (0i64, 0i64)
    } else {
        let now = get_time_us();
        if now >= deadline {
            (0i64, 0i64)
        } else {
            let rem_us = deadline - now;
            ((rem_us / 1_000_000) as i64, ((rem_us % 1_000_000) * 1_000) as i64)
        }
    };

    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&interval_sec.to_ne_bytes());
    out[8..16].copy_from_slice(&interval_nsec.to_ne_bytes());
    out[16..24].copy_from_slice(&value_sec.to_ne_bytes());
    out[24..32].copy_from_slice(&value_nsec.to_ne_bytes());

    // 写回用户空间
    let mut inner = process.inner_exclusive_access();
    let bufs = inner.memory_set.translated_byte_buffer(curr_value, 32, 1);
    let mut off = 0;
    for buf in bufs {
        let len = buf.len().min(32 - off);
        buf[..len].copy_from_slice(&out[off..off + len]);
        off += len;
        if off >= 32 { break; }
    }
    0
}
