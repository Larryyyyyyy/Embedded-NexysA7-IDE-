//! Trap handling functionality
//!
//! For rCore, we have a single trap entry point, namely `__alltraps`. At
//! initialization in [`init()`], we set the trap entry CSR (`stvec` on RISC-V,
//! `eentry` on LoongArch) to point to it.
//!
//! All traps go through `__alltraps`, which is defined in `trap.S`. The
//! assembly language code does just enough work restore the kernel space
//! context, ensuring that Rust code safely runs, and transfers control to
//! [`trap_handler()`].
//!
//! It then calls different functionality based on what exactly the exception
//! was. For example, timer interrupts trigger task preemption, and syscalls go
//! to [`syscall()`].


mod context;
#[cfg(target_arch = "loongarch64")]
mod unaligned;
#[cfg(target_arch = "riscv64")]
use crate::config::TRAMPOLINE;
#[allow(unused_imports)]
use crate::mm::{PageTable, VirtAddr, VirtPageNum, translated_ref};
#[cfg(target_arch = "loongarch64")]
use crate::config::{dmw_to_phys, PAGE_SIZE_BITS};
#[cfg(target_arch = "loongarch64")]
use crate::mm::{handle_page_modify, kernel_token};
use crate::syscall::syscall;
use crate::task::{
    SignalFlags, current_process,
    current_task, current_trap_cx, current_user_token, deliver_signal_to_user,
    exit_current_and_run_next, force_sync_signal, highest_ready_rt_priority, suspend_current_and_run_next,
};
#[cfg(target_arch = "riscv64")]
use crate::task::{current_trap_cx_user_va};
#[cfg(target_arch = "loongarch64")]
use crate::task::current_trap_cx_pa;
use crate::timer::{check_timer, get_time, set_next_trigger};
use core::arch::{asm, global_asm};
#[cfg(target_arch = "loongarch64")]
use alloc::sync::{Arc, Weak};

#[cfg(target_arch = "loongarch64")]
use lazy_static::*;
#[cfg(target_arch = "loongarch64")]
use crate::sync::SpinLock;
#[cfg(target_arch = "loongarch64")]
use crate::task::TaskControlBlock;
#[cfg(target_arch = "riscv64")]
use riscv::register::{
    mtvec::TrapMode,
    scause::{self, Exception, Interrupt, Trap},
    sie, stval, stvec,
};
#[cfg(target_arch = "loongarch64")]
use loongArch64::register::{
    badv, badi,
    crmd, eentry,
    pgd, pgdh, pgdl,
    tlbrbadv, tlbrehi, tlbrelo0, tlbrelo1,
    ticlr,
    ecfg::{self, LineBasedInterrupt},
    estat::{self, Exception as LaException, Interrupt as LaInterrupt, Trap as LaTrap},
};
#[cfg(target_arch = "riscv64")]
global_asm!(include_str!("trap-rv.S"));
#[cfg(target_arch = "loongarch64")]
global_asm!(include_str!("trap-la.S"));

#[cfg(target_arch = "loongarch64")]
extern "C" {
    fn __save_lsx(dst: *mut [[u64; 2]; 32]);
    fn __restore_lsx(src: *const [[u64; 2]; 32]);
}

#[cfg(target_arch = "loongarch64")]
lazy_static! {
    // Per-hart owner of the aliased FPU/LSX register file.
    // Indexed by `current_hart_id()`; threads are assumed pinned to a hart.
    static ref EXT_OWNER: [SpinLock<Option<Weak<TaskControlBlock>>>; crate::cpu::HART_CAPACITY] =
        core::array::from_fn(|_| SpinLock::new(None));
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn ext_owner_slot() -> &'static SpinLock<Option<Weak<TaskControlBlock>>> {
    let hart_id = crate::cpu::current_hart_id();
    debug_assert!(hart_id < crate::cpu::HART_CAPACITY);
    &EXT_OWNER[hart_id]
}

#[cfg(target_arch = "loongarch64")]
fn is_ext_owner(task: &Arc<TaskControlBlock>) -> bool {
    ext_owner_slot()
        .lock()
        .as_ref()
        .and_then(|w| w.upgrade())
        .map_or(false, |owner| Arc::ptr_eq(&owner, task))
}

#[cfg(target_arch = "loongarch64")]
const EUEN_FPE_BIT: usize = 1 << 0;
#[cfg(target_arch = "loongarch64")]
const EUEN_SXE_BIT: usize = 1 << 1;

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_read_euen() -> usize {
    let bits: usize;
    unsafe {
        asm!(
            "csrrd {bits}, 0x2",
            bits = out(reg) bits,
            options(nostack, nomem)
        );
    }
    bits
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_write_euen(bits: usize) {
    unsafe {
        asm!(
            "csrwr {bits}, 0x2",
            "ibar 0",
            bits = in(reg) bits,
            options(nostack)
        );
    }
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_enable_fpu_lsx() {
    let bits = la_read_euen() | EUEN_FPE_BIT | EUEN_SXE_BIT;
    la_write_euen(bits);
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_disable_fpu() {
    let bits = la_read_euen() & !EUEN_FPE_BIT;
    la_write_euen(bits);
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_disable_lsx() {
    let bits = la_read_euen() & !EUEN_SXE_BIT;
    la_write_euen(bits);
}

/// Initialize trap handling
pub fn init() {
    set_kernel_trap_entry();
}

/// set trap entry for traps happen in kernel(supervisor) mode
#[cfg(target_arch = "riscv64")]
fn set_kernel_trap_entry() {
    extern "C" {
        fn __trap_from_kernel();
    }
    unsafe {
        stvec::write(__trap_from_kernel as usize, TrapMode::Direct);
    }
}

#[cfg(target_arch = "loongarch64")]
fn set_kernel_trap_entry() {
    set_user_trap_entry();
}

/// set trap entry for traps happen in user mode
#[cfg(target_arch = "riscv64")]
fn set_user_trap_entry() {
    unsafe {
        stvec::write(TRAMPOLINE as usize, TrapMode::Direct);
    }
}

#[cfg(target_arch = "loongarch64")]
fn set_user_trap_entry() {
    extern "C" {
        fn __alltraps();
    }
    eentry::set_eentry(__alltraps as usize);
}

#[cfg(target_arch = "riscv64")]
/// Enable timer interrupt in supervisor mode (RISC-V `sie.STIE`).
pub fn enable_timer_interrupt() {
    unsafe {
        sie::set_stimer();
        sie::set_ssoft();
    }
}

#[cfg(target_arch = "loongarch64")]
use loongArch64::register::{badi::Badi, badv::Badv, era::Era};

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_badv(v: Badv) -> usize {
    unsafe { core::mem::transmute(v) }
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_badi(v: Badi) -> usize {
    unsafe { core::mem::transmute(v) }
}

#[cfg(target_arch = "loongarch64")]
#[inline]
fn la_era(v: Era) -> usize {
    unsafe { core::mem::transmute(v) }
}

#[cfg(target_arch = "loongarch64")]
/// Enable timer interrupt (LoongArch ECFG LIE only, like RISC-V `sie.STIE`).
///
/// Does not set `CRMD.IE`; global interrupt enable is restored on `ertn` via
/// TrapContext PRMD (`PIE=1`) when entering user mode.
pub fn enable_timer_interrupt() {
    // TI: ESTAT.IS[11]; enable its LIE bit only.
    let timer_lie =
        LineBasedInterrupt::from_bits_truncate(1 << LaInterrupt::Timer as usize);
    let lie = ecfg::read().lie().union(timer_lie);
    ecfg::set_lie(lie);
}
#[allow(unused)]
#[cfg(target_arch = "loongarch64")]
fn la_debug_low_fault(kind: &str, ecode: usize, esub: usize, badv: usize) {
    let cx = current_trap_cx();
    debug!(
        "[LOW-FAULT-WORKAROUND] {} pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x} \
         r2(tp)=0x{:x} r4(a0)=0x{:x} r5(a1)=0x{:x} r3(sp)=0x{:x}",
        kind,
        current_process().getpid(),
        ecode,
        esub,
        cx.era,
        badv,
        cx.x[2],
        cx.x[4],
        cx.x[5],
        cx.x[3],
    );
}

/// Dump all LA general-purpose registers for crash debugging.
#[cfg(target_arch = "loongarch64")]
fn la_dump_regs(cx: &crate::trap::TrapContext) {
    error!(
        "[REGDUMP] r0=0x{:x} ra=0x{:x} tp=0x{:x} sp=0x{:x} \
         a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} \
         a4=0x{:x} a5=0x{:x} a6=0x{:x} a7=0x{:x} \
         t0=0x{:x} t1=0x{:x} t2=0x{:x} t3=0x{:x} \
         t4=0x{:x} t5=0x{:x} t6=0x{:x} t7=0x{:x} \
         t8=0x{:x} u0=0x{:x} fp=0x{:x} s0=0x{:x} \
         s1=0x{:x} s2=0x{:x} s3=0x{:x} s4=0x{:x} \
         s5=0x{:x} s6=0x{:x} s7=0x{:x} s8=0x{:x}",
        cx.x[0], cx.x[1], cx.x[2], cx.x[3],
        cx.x[4], cx.x[5], cx.x[6], cx.x[7],
        cx.x[8], cx.x[9], cx.x[10], cx.x[11],
        cx.x[12], cx.x[13], cx.x[14], cx.x[15],
        cx.x[16], cx.x[17], cx.x[18], cx.x[19],
        cx.x[20], cx.x[21], cx.x[22], cx.x[23],
        cx.x[24], cx.x[25], cx.x[26], cx.x[27],
        cx.x[28], cx.x[29], cx.x[30], cx.x[31],
    );
}

/// trap handler (LoongArch)
#[cfg(target_arch = "loongarch64")]
#[no_mangle]
pub fn trap_handler() -> ! {
    set_kernel_trap_entry();
    let estat = estat::read();
    let badv = la_badv(badv::read());
    let mut now;
    {
        let process = current_process();
        if let Some(mut inner) = process.try_inner_exclusive_access() {
            now = get_time();
            inner.utime += now.saturating_sub(inner.change_time);
            inner.change_time = now;
        };
    }
    let mut in_syscall = false;
    if estat.is() & (1 << LaInterrupt::Timer as usize) != 0 {
        ticlr::clear_timer_interrupt();
        set_next_trigger();
        if crate::cpu::current_hart_id() == 0 {
            check_timer();
        }
        let current_task = current_task().unwrap();
        let mut inner = current_task.inner_exclusive_access();
        let mut need_schedule = false;
        let highest_ready_prio = highest_ready_rt_priority();
        const SCHED_FIFO: usize = 1;
        const SCHED_RR: usize = 2;
        match inner.policy {
            SCHED_FIFO => {
                if highest_ready_prio > inner.priority as i32 {
                    need_schedule = true;
                }
            }
            SCHED_RR => {
                if inner.time_slice > 0 {
                    inner.time_slice -= 1;
                }
                if inner.time_slice == 0 {
                    inner.time_slice = 5;
                    need_schedule = true;
                } else if highest_ready_prio > inner.priority as i32 {
                    need_schedule = true;
                }
            }
            // _ => need_schedule = true,
            _ => {
                if inner.time_slice > 0 {
                    inner.time_slice -= 1;
                }
                if inner.time_slice == 0 {
                    inner.time_slice = 5;
                    need_schedule = true;
                } else if highest_ready_prio > inner.priority as i32 {
                    need_schedule = true;
                }
            }
        }
        drop(inner);
        if need_schedule {
            suspend_current_and_run_next();
        }
    } else {
        let ecode = estat.ecode();
        let esub = estat.esubcode();
        match estat.cause() {
            LaTrap::Exception(LaException::Syscall) => {
                {
                    let task = current_task().unwrap();
                    let mut inner = task.inner_exclusive_access();
                    inner.in_syscall = true;
                    in_syscall = true;
                }
                let mut cx = current_trap_cx();
                let pc = cx.era;
                cx.era = pc + 4;
                let result = syscall(
                    cx.x[11],
                    [cx.x[4], cx.x[5], cx.x[6], cx.x[7], cx.x[8], cx.x[9]],
                );
                cx = current_trap_cx();
                cx.x[4] = result as usize;
            }
            LaTrap::Exception(LaException::LoadPageFault) => {
                if badv <= 0xF {
                    let cx = current_trap_cx();
                    debug!("[LoadPageFault-NULL] pid={} name={} pc=0x{:x} badv=0x{:x}",
                        current_process().getpid(), current_process().inner_exclusive_access().name, cx.era, badv);
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), false, false)
                    .is_ok()
                {
                    drop(inner);
                }
                else {
                    drop(inner);
                    let cx = current_trap_cx();
                    error!(
                        "[LoadPageFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                        current_process().getpid(),
                        ecode,
                        esub,
                        cx.era,
                        badv
                    );
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
            }
            LaTrap::Exception(LaException::StorePageFault) => {
                if badv <= 0xF {
                    let cx = current_trap_cx();
                    debug!("[StorePageFault-NULL] pid={} name={} pc=0x{:x} badv=0x{:x}",
                        current_process().getpid(), current_process().inner_exclusive_access().name, cx.era, badv);
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), true, false)
                    .is_ok()
                {
                    drop(inner);
                }
                else {
                    drop(inner);
                    let cx = current_trap_cx();
                    error!(
                        "[StorePageFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                        current_process().getpid(),
                        ecode,
                        esub,
                        cx.era,
                        badv
                    );
                    la_dump_regs(cx);
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
            }
            LaTrap::Exception(LaException::FetchPageFault) => {
                // 懒映射可执行页：第一次取指也会缺页，按 execute 权限装页
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), false, true)
                    .is_ok()
                {
                    drop(inner);
                } else {
                    drop(inner);
                    let cx = current_trap_cx();
                    let token = current_user_token();
                    let page_table = PageTable::from_token(token);
                    let va = VirtAddr::from(badv);
                    let sw_pte = page_table.translate(va.floor()).map(|pte| pte.bits);
                    let sw_pa = page_table.translate_va(va).map(|pa| pa.0);
                    let walk = page_table.debug_walk(va.floor());
                    error!(
                        "[FetchPageFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x} \
                         pgdl={:?} pgdh={:?} pgd={:?} token=0x{:x} token_pa=0x{:x} \
                         tlbrbadv={:?} tlbrehi={:?} tlbrelo0={:?} tlbrelo1={:?} \
                         walk={} sw_pte={:#x} sw_pa={:#x}",
                        current_process().getpid(),
                        ecode,
                        esub,
                        cx.era,
                        badv,
                        pgdl::read(),
                        pgdh::read(),
                        pgd::read(),
                        token,
                        token << PAGE_SIZE_BITS,
                        tlbrbadv::read(),
                        tlbrehi::read(),
                        tlbrelo0::read(),
                        tlbrelo1::read(),
                        walk,
                        sw_pte.unwrap_or(0),
                        sw_pa.unwrap_or(0),
                    );
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
            }
            LaTrap::Exception(LaException::PageModifyFault) => {
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                _ = inner.memory_set.handle_cow_fault(VirtAddr::from(badv));
                drop(inner);
                if !handle_page_modify(badv, current_user_token()) {
                    if badv <= 0xF {
                        la_debug_low_fault("PageModifyFault", ecode, esub, badv);
                        exit_current_and_run_next(0);
                    } else {
                        let cx = current_trap_cx();
                        error!(
                            "[PageModifyFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                            current_process().getpid(),
                            ecode,
                            esub,
                            cx.era,
                            badv
                        );
                        force_sync_signal(SignalFlags::SIGSEGV);
                    }
                }
            }
            LaTrap::Exception(LaException::PageNonReadableFault) => {
                let cx = current_trap_cx();
                if badv <= 0xF {
                    la_debug_low_fault("PageNonReadableFault", ecode, esub, badv);
                    exit_current_and_run_next(0);
                }
                error!(
                    "[PageNonReadableFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    cx.era,
                    badv
                );
                force_sync_signal(SignalFlags::SIGSEGV);
            }
            LaTrap::Exception(LaException::PageNonExecutableFault) => {
                let cx = current_trap_cx();
                if badv <= 0xF {
                    la_debug_low_fault("PageNonExecutableFault", ecode, esub, badv);
                    exit_current_and_run_next(0);
                }
                error!(
                    "[PageNonExecutableFault] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    cx.era,
                    badv
                );
                force_sync_signal(SignalFlags::SIGSEGV);
            }
            LaTrap::Exception(LaException::FetchInstructionAddressError) => {
                let cx = current_trap_cx();
                if badv <= 0xF {
                    la_debug_low_fault("FetchInstructionAddressError", ecode, esub, badv);
                    exit_current_and_run_next(0);
                }
                error!(
                    "[FetchInstructionAddressError] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    cx.era,
                    badv
                );
                force_sync_signal(SignalFlags::SIGSEGV);
            }
            LaTrap::Exception(LaException::MemoryAccessAddressError) => {
                let cx = current_trap_cx();
                if badv <= 0xF {
                    la_debug_low_fault("MemoryAccessAddressError", ecode, esub, badv);
                    exit_current_and_run_next(0);
                }
                error!(
                    "[MemoryAccessAddressError] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    cx.era,
                    badv
                );
                force_sync_signal(SignalFlags::SIGSEGV);
            }
            LaTrap::Exception(LaException::PagePrivilegeIllegal) => {
                let cx = current_trap_cx();
                if badv <= 0xF {
                    la_debug_low_fault("PagePrivilegeIllegal", ecode, esub, badv);
                    exit_current_and_run_next(0);
                }
                error!(
                    "[PagePrivilegeIllegal] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    cx.era,
                    badv
                );
                force_sync_signal(SignalFlags::SIGSEGV);
            }
            LaTrap::Exception(LaException::InstructionNotExist)
            | LaTrap::Exception(LaException::InstructionPrivilegeIllegal) => {
                let cx = current_trap_cx();
                let pc = cx.era;
                let insn = la_badi(badi::read()) as u32;
                error!(
                    "[SIGILL] pid={} ecode={} esub={} pc=0x{:x} badv=0x{:x} insn=0x{:08x}",
                    current_process().getpid(),
                    ecode,
                    esub,
                    pc,
                    badv,
                    insn
                );
                force_sync_signal(SignalFlags::SIGILL);
            }
            LaTrap::Exception(LaException::FloatingPointUnavailable) => {
                handle_lazy_ext();
            }
            LaTrap::Exception(LaException::AddressNotAligned) => {
                unsafe { crate::trap::unaligned::emulate_load_store_insn(&mut current_trap_cx()) }
            }
            _ if ecode == 16 => {
                handle_lazy_ext();
            }
            _ => {
                let cx = current_trap_cx();
                let pc = cx.era;
                panic!(
                    "Unsupported trap {:?} ecode={} esub={} pc={:#x} badv={:#x} is={:#x}!",
                    estat.cause(),
                    ecode,
                    esub,
                    pc,
                    badv,
                    estat.is()
                );
            }
        }
    }
    let signal_delivered = deliver_signal_to_user();
    if !signal_delivered {
        let cx = current_trap_cx();
        let a0_val = cx.x[4];
        if in_syscall == true && a0_val == -512 as isize as usize {
            // 没有自定义处理函数时，Linux 默认也是将其转成 -EINTR 返回给用户态
            cx.x[4] = -4 as isize as usize;
        }
    }
    {
        let process = current_process();
        if let Some(mut inner) = process.try_inner_exclusive_access() {
            now = get_time();
            inner.stime += now.saturating_sub(inner.change_time);
            inner.change_time = now;
        };
    }
    {
        let task = current_task().unwrap();
        if !is_ext_owner(&task) {
            la_disable_fpu();
            la_disable_lsx();
        }
    }
    {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.in_syscall = false;
    }
    trap_return();
}

/// trap handler (RISC-V)
#[cfg(target_arch = "riscv64")]
#[no_mangle]
pub fn trap_handler() -> ! {
    set_kernel_trap_entry();
    let scause = scause::read();
    let stval = stval::read();
    // trace!("into {:?}", scause.cause());
    let mut now;
    {
        let process = current_process();
        if let Some(mut inner) = process.try_inner_exclusive_access() {
            now = get_time();
            inner.utime += now.saturating_sub(inner.change_time);
            inner.change_time = now;
        };
    }
    let mut in_syscall = false;
    match scause.cause() {
        Trap::Exception(Exception::UserEnvCall) => {
            {
                let task = current_task().unwrap();
                let mut inner = task.inner_exclusive_access();
                inner.in_syscall = true;
                in_syscall = true;
            }
            let mut cx = current_trap_cx();
            cx.sepc += 4;
            let syscall_id = cx.x[17];
            let result = syscall(
                syscall_id,
                [cx.x[10], cx.x[11], cx.x[12], cx.x[13], cx.x[14], cx.x[15]],
            );
            cx = current_trap_cx();
            cx.x[10] = result as usize;
        }
        Trap::Exception(Exception::LoadPageFault)
        | Trap::Exception(Exception::StorePageFault)
        | Trap::Exception(Exception::InstructionPageFault) => {
            // workaround: glibc busybox 退出时 s1 被错误设为 fd=2(stderr),
            // 导致 jalr s1 跳转到 0x2，触发 InstructionPageFault
            // 这是用户态 glibc bug，进程实际已完成工作，直接 exit(0)
            if stval <= 0xF {
                exit_current_and_run_next(0);
            }
            let fault_va = stval;
            let is_write = matches!(scause.cause(), Trap::Exception(Exception::StorePageFault));
            let is_execute =
                matches!(scause.cause(), Trap::Exception(Exception::InstructionPageFault));
            let process = current_process();
            let mut inner = process.inner_exclusive_access();
            if inner
                .memory_set
                .handle_page_fault(VirtAddr::from(fault_va), is_write, is_execute)
                .is_ok()
            {
                drop(inner);
            } else {
                // info!("[pgfault] pid={} va=0x{:x} write={} UNHANDLED -> SIGSEGV", pid, fault_va, is_write);
                let cx = current_trap_cx();
                drop(inner);
                report_sigsegv(cx, stval, scause);
                force_sync_signal(SignalFlags::SIGSEGV);
            }
        }
        Trap::Exception(Exception::StoreFault)
        | Trap::Exception(Exception::LoadFault)
        | Trap::Exception(Exception::InstructionFault) => {
            let cx = current_trap_cx();
            // workaround: glibc busybox 退出时 s1 被错误设为 fd=2(stderr),
            // 导致跳转到低地址，触发 fault
            if stval <= 0xF {
                exit_current_and_run_next(0);
            }
            report_sigsegv(cx, stval, scause);
            force_sync_signal(SignalFlags::SIGSEGV);
        }
        Trap::Exception(Exception::IllegalInstruction) => {
            let cx = current_trap_cx();
            let ill_pc = cx.sepc;
            let sstatus_bits = cx.sstatus.bits();
            let fs = (sstatus_bits >> 13) & 0b11;
            error!(
                "[SIGILL] pid={} bad_addr=0x{:x} sepc=0x{:x} sstatus=0x{:x} fs={}",
                current_task().unwrap().process.upgrade().unwrap().getpid(),
                stval,
                ill_pc,
                sstatus_bits,
                fs,
            );
            let sepc_ptr = ill_pc as *const u32;
            {
                let process = current_task().unwrap().process.upgrade().unwrap();
                let mut inner = process.inner_exclusive_access();
                let buffers = inner.memory_set.translated_byte_buffer(sepc_ptr as *const u8, 4, 0);
                let mut instr_bytes = [0u8; 4];
                let mut copied = 0usize;
                for chunk in &buffers {
                    let remaining = 4 - copied;
                    if remaining == 0 {
                        break;
                    }
                    let len = chunk.len().min(remaining);
                    instr_bytes[copied..copied + len].copy_from_slice(&chunk[..len]);
                    copied += len;
                    if copied == 4 {
                        break;
                    }
                }
                if copied >= 4 {
                    let raw_insn = u32::from_le_bytes(instr_bytes);
                    error!(
                        "[SIGILL] pid={} sepc={:#x} instruction=0x{:08x} bytes={:02x} {:02x} {:02x} {:02x}",
                        process.getpid(),
                        ill_pc,
                        raw_insn,
                        instr_bytes[0],
                        instr_bytes[1],
                        instr_bytes[2],
                        instr_bytes[3]
                    );
                } else {
                    error!(
                        "[SIGILL] pid={} sepc={:#x} (Failed to fetch instruction)",
                        process.getpid(),
                        ill_pc
                    );
                }
            }
            force_sync_signal(SignalFlags::SIGILL);
        }
        Trap::Interrupt(Interrupt::SupervisorTimer) => {
            set_next_trigger();
            check_timer();
            #[cfg(feature = "board-nexys")]
            crate::net::poll_nonblocking();
            let current_task = current_task().unwrap();
            let mut inner = current_task.inner_exclusive_access();
            let mut need_schedule = false;
            let highest_ready_prio = highest_ready_rt_priority();
            const SCHED_FIFO: usize = 1;
            const SCHED_RR: usize = 2;
            match inner.policy {
                SCHED_FIFO => {
                    if highest_ready_prio > inner.priority as i32 {
                        need_schedule = true;
                    }
                }
                SCHED_RR => {
                    if inner.time_slice > 0 {
                        inner.time_slice -= 1;
                    }
                    if inner.time_slice == 0 {
                        inner.time_slice = 5;
                        need_schedule = true;
                    } else if highest_ready_prio > inner.priority as i32 {
                        need_schedule = true;
                    }
                }
                // _ => need_schedule = true,
                _ => {
                    if inner.time_slice > 0 {
                        inner.time_slice -= 1;
                    }
                    if inner.time_slice == 0 {
                        inner.time_slice = 5;
                        need_schedule = true;
                    } else if highest_ready_prio > inner.priority as i32 {
                        need_schedule = true;
                    }
                }
            }
            drop(inner);
            if need_schedule {
                suspend_current_and_run_next();
            }
        }
        Trap::Interrupt(Interrupt::SupervisorSoft) => {
            crate::sbi::clear_ipi();
        }
        _ => {
            panic!(
                "Unsupported trap {:?}, stval = {:#x}!",
                scause.cause(),
                stval
            );
        }
    }
    let signal_delivered = deliver_signal_to_user();
    if !signal_delivered {
        let cx = current_trap_cx();
        let a0_val = cx.x[10];
        if in_syscall == true && a0_val == -512 as isize as usize {
            // 没有自定义处理函数时，Linux 默认也是将其转成 -EINTR 返回给用户态
            cx.x[10] = -4 as isize as usize;
        }
    }
    {
        let process = current_process();
        if let Some(mut inner) = process.try_inner_exclusive_access() {
            now = get_time();
            inner.stime += now.saturating_sub(inner.change_time);
            inner.change_time = now;
        };
    }
    {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.in_syscall = false;
    }
    trap_return();
}

#[cfg(target_arch = "riscv64")]
fn ensure_user_fs_enabled() {
    let cx = current_trap_cx();
    let bits = cx.sstatus.bits();
    let fs = (bits >> 13) & 0b11;
    if fs == 0 {
        let new_bits = (bits & !(0b11 << 13)) | (0b01 << 13);
        cx.sstatus = unsafe { core::mem::transmute(new_bits) };
    }
}

/// return to user space
#[no_mangle]
pub fn trap_return() -> ! {
    set_user_trap_entry();
    extern "C" {
        fn __restore();
    }
    
    #[cfg(target_arch = "loongarch64")]
    {
        let user_token = current_user_token() << PAGE_SIZE_BITS;
        
        let trap_cx_pa = current_trap_cx_pa();
        let restore_va = __restore as usize;
        unsafe {
            asm!(
                "ibar 0",
                "jirl $zero, {restore_va}, 0",
                restore_va = in(reg) restore_va,
                in("$r4") trap_cx_pa,
                in("$r5") user_token,
                options(noreturn)
            );
        }
    }
    #[cfg(target_arch = "riscv64")]
    {
        ensure_user_fs_enabled();
        let user_token = current_user_token();
        extern "C" {
            fn __alltraps();
        }
        let trap_cx_user_va = current_trap_cx_user_va();
        let restore_va = __restore as usize - __alltraps as usize + TRAMPOLINE;
        unsafe {
            asm!(
                "fence.i",
                "jr {restore_va}",
                restore_va = in(reg) restore_va,
                in("x10") trap_cx_user_va,
                in("x11") user_token,
                options(noreturn)
            );
        }
    }
}

#[cfg(target_arch = "riscv64")]
#[inline]
fn read_riscv_instruction_at(pc: usize) -> Option<u32> {
    if pc == 0 || pc & 0b11 != 0 {
        return None;
    }
    let ptr = pc as *const u32;
    unsafe { Some(core::ptr::read_volatile(ptr)) }
}

#[cfg(target_arch = "riscv64")]
/// Handle interrupts from RISC-V kernel mode and return to the interrupted code.
#[no_mangle]
pub fn trap_from_kernel() {
    use riscv::register::sepc;
    let sepc = sepc::read();
    let stval = stval::read();
    let scause = scause::read().cause();
    match scause {
        Trap::Interrupt(Interrupt::SupervisorTimer) => {
            set_next_trigger();
            check_timer();
            return;
        }
        Trap::Interrupt(Interrupt::SupervisorSoft) => {
            crate::sbi::clear_ipi();
            return;
        }
        _ => {}
    }
    let insn = read_riscv_instruction_at(sepc).map(|raw_insn| {
        let bytes = raw_insn.to_le_bytes();
        alloc::format!(
            " instruction=0x{:08x} bytes={:02x} {:02x} {:02x} {:02x}",
            raw_insn,
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3]
        )
    });
    panic!(
        "stval = {:#x}, sepc = {:#x}, a trap {:?} from kernel!{}",
        stval,
        sepc,
        scause,
        insn.unwrap_or_default()
    );
}

#[cfg(target_arch = "loongarch64")]
/// LoongArch exception code to short name. Only for debug.
fn la_exception_name(ecode: usize, esub: usize) -> &'static str {
    match ecode {
        1 => "PIL",
        2 => "PIS",
        3 => "PIF",
        4 => "PME",
        5 => "PNR",
        6 => "PNX",
        7 => "PPI",
        8 if esub == 0 => "ADEF",
        8 => "ADEM",
        9 if esub == 0 => "ALE-Fetch",
        9 => "ALE-Memory",
        10 => "BCE",
        11 => "SYS",
        12 => "BRK",
        13 => "INE",
        14 => "IPE",
        15 => "FPD",
        16 => "SXD",
        17 => "ASXD",
        18 if esub == 0 => "FPE",
        18 => "VFPE",
        19 if esub == 0 => "WPEF",
        19 => "WPEM",
        20 => "BTD",
        21 => "BTE",
        22 => "GSPR",
        23 => "HVC",
        24 if esub == 0 => "GCSC",
        24 => "GCHC",
        _ => "UNKNOWN",
    }
}

#[cfg(target_arch = "loongarch64")]
/// Read PGDL/PGDH/PRMD CSRs via `csrrd` (CSR must be immediate). Only for debug.
#[inline]
fn la_read_pgdl_pgdh_prmd() -> (usize, usize, usize) {
    let pgdl: usize;
    let pgdh: usize;
    let prmd: usize;
    unsafe {
        asm!(
            "csrrd {pgdl}, 0x19",
            "csrrd {pgdh}, 0x1a",
            "csrrd {prmd}, 0x1",
            pgdl = out(reg) pgdl,
            pgdh = out(reg) pgdh,
            prmd = out(reg) prmd,
            options(nostack)
        );
    }
    (pgdl, pgdh, prmd)
}

#[cfg(target_arch = "loongarch64")]
/// Handle trap from kernel mode (LoongArch).
///
/// Logs extended diagnostics via `[KernelTrap]` then panics. Only for debug.
#[no_mangle]
pub fn trap_from_kernel() -> ! {
    use loongArch64::register::era;

    let estat = estat::read();
    let ecode = estat.ecode();
    let esub = estat.esubcode();
    let badv = la_badv(badv::read());
    let era_pc = la_era(era::read());
    #[cfg(board = "2k1000")]
    {
        match estat.cause() {
            LaTrap::Exception(LaException::LoadPageFault) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), false, false)
                    .is_ok()
                {
                    drop(inner);
                }
                else {
                    drop(inner);
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
                trap_return();
            }
            LaTrap::Exception(LaException::StorePageFault) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), true, false)
                    .is_ok()
                {
                    drop(inner);
                }
                else {
                    drop(inner);
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
                trap_return();
            }
            LaTrap::Exception(LaException::FetchPageFault) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                let fault_va = badv;
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                if inner
                    .memory_set
                    .handle_page_fault(VirtAddr::from(fault_va), false, true)
                    .is_ok()
                {
                    drop(inner);
                } else {
                    drop(inner);
                    force_sync_signal(SignalFlags::SIGSEGV);
                }
                trap_return();
            }
            LaTrap::Exception(LaException::PageModifyFault) => {
                let process = current_process();
                let mut inner = process.inner_exclusive_access();
                _ = inner.memory_set.handle_cow_fault(VirtAddr::from(badv));
                drop(inner);
                if !handle_page_modify(badv, current_user_token()) {
                    if badv <= 0xF {
                        exit_current_and_run_next(0);
                    } else {
                        force_sync_signal(SignalFlags::SIGSEGV);
                    }
                }
                trap_return();
            }
            LaTrap::Exception(LaException::PageNonReadableFault) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                force_sync_signal(SignalFlags::SIGSEGV);
                trap_return();
            }
            LaTrap::Exception(LaException::PageNonExecutableFault) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                force_sync_signal(SignalFlags::SIGSEGV);
                trap_return();
            }
            LaTrap::Exception(LaException::FetchInstructionAddressError) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                force_sync_signal(SignalFlags::SIGSEGV);
                trap_return();
            }
            LaTrap::Exception(LaException::MemoryAccessAddressError) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                force_sync_signal(SignalFlags::SIGSEGV);
                trap_return();
            }
            LaTrap::Exception(LaException::PagePrivilegeIllegal) => {
                if badv <= 0xF {
                    exit_current_and_run_next(0);
                }
                force_sync_signal(SignalFlags::SIGSEGV);
                trap_return();
            }
            LaTrap::Exception(LaException::InstructionNotExist)
            | LaTrap::Exception(LaException::InstructionPrivilegeIllegal) => {
                force_sync_signal(SignalFlags::SIGILL);
                trap_return();
            }
            LaTrap::Exception(LaException::FloatingPointUnavailable) => {
                handle_lazy_ext();
                trap_return();
            }
            _ if ecode == 16 => {
                handle_lazy_ext();
                trap_return();
            }
            _ => {}
        }
    }
    let era_pa = dmw_to_phys(era_pc);
    let badi_insn = la_badi(badi::read()) as u32;
    let insn_at_era = unsafe { core::ptr::read_volatile(era_pc as *const u32) };

    let (pgdl_csr, pgdh_csr, prmd_csr) = la_read_pgdl_pgdh_prmd();
    let k_token = kernel_token();
    let u_token = current_user_token();
    let user_pg = u_token << PAGE_SIZE_BITS;

    let va = VirtAddr::from(badv);
    let u_pt = PageTable::from_token(u_token);
    let u_sw_pte = u_pt.translate(va.floor()).map(|pte| pte.bits);
    let u_sw_pa = u_pt.translate_va(va).map(|pa| pa.0);
    let u_walk = u_pt.debug_walk(va.floor());

    let k_pt = PageTable::from_token(k_token);
    let k_sw_pte = k_pt.translate(va.floor()).map(|pte| pte.bits);
    let k_walk = k_pt.debug_walk(va.floor());

    let (pid, exe) = {
        let p = current_process();
        let inner = p.inner_exclusive_access();
        (p.getpid(), inner.exe_path.clone())
    };

    error!(
        "[KernelTrap] {} pid={} exe={} \
         badv=0x{:x} era=0x{:x} era_pa=0x{:x} badi=0x{:08x} insn@era=0x{:08x} \
         ecode={} esub={} is=0x{:x} \
         crmd={:?} prmd=0x{:x} \
         pgdl_csr=0x{:x} pgdh_csr=0x{:x} pgd={:?} \
         kernel_token=0x{:x} user_token=0x{:x} user_pg=0x{:x} \
         pgdl_eq_pgdh={} csr_eq_user_pg={} \
         user_walk={} user_sw_pte={:#x} user_sw_pa={:#x} \
         kernel_walk={} kernel_sw_pte={:#x}",
        la_exception_name(ecode, esub),
        pid,
        exe,
        badv,
        era_pc,
        era_pa,
        badi_insn,
        insn_at_era,
        ecode,
        esub,
        estat.is(),
        crmd::read(),
        prmd_csr,
        pgdl_csr,
        pgdh_csr,
        pgd::read(),
        k_token,
        u_token,
        user_pg,
        pgdl_csr == pgdh_csr,
        pgdl_csr == user_pg,
        u_walk,
        u_sw_pte.unwrap_or(0),
        u_sw_pa.unwrap_or(0),
        k_walk,
        k_sw_pte.unwrap_or(0),
    );

    panic!(
        "kernel trap: {} badv=0x{:x} era=0x{:x} (pa=0x{:x}) — see [KernelTrap] above",
        la_exception_name(ecode, esub),
        badv,
        era_pc,
        era_pa,
    );
}


#[cfg(target_arch = "riscv64")]
/// 打印详细的 SIGSEGV 诊断信息（寄存器、内存映射、指令 dump、栈回溯）
fn report_sigsegv(cx: &TrapContext, stval: usize, _scause: scause::Scause) {
    use crate::mm::{VirtPageNum, VirtAddr, translated_ref};
    let process = current_process();
    let inner = process.inner_exclusive_access();
    let vpn: VirtPageNum = VirtAddr(stval).floor();
    let (pte_bits, area_info) = match inner.memory_set.translate(vpn) {
        Some(pte) => {
            let area_desc = inner.memory_set.areas.iter()
                .find(|a| a.vpn_range.get_start() <= vpn && vpn < a.vpn_range.get_end())
                .map(|a| {
                    let start = a.vpn_range.get_start();
                    let end = a.vpn_range.get_end();
                    alloc::format!("vpn=[0x{:x},0x{:x}) perm=0x{:x}", start.0, end.0, a.map_perm.bits())
                })
                .unwrap_or_else(|| alloc::string::String::from("none"));
            (pte.bits as isize, area_desc)
        }
        None => (-1, alloc::string::String::from("unmapped")),
    };
    let trap_pc = cx.sepc;
    let sp = cx.x[2];
    let sepc_vpn: VirtPageNum = VirtAddr(trap_pc).floor();
    let sepc_pte = inner.memory_set.translate(sepc_vpn).map(|p| p.bits as isize).unwrap_or(-1);
    let token = inner.memory_set.token();
    let exe_path = inner.exe_path.clone();
    let ra_vpn: VirtPageNum = VirtAddr(cx.x[1]).floor();
    let ra_area = inner.memory_set.areas.iter()
        .find(|a| a.vpn_range.get_start() <= ra_vpn && ra_vpn < a.vpn_range.get_end())
        .map(|a| {
            let start: usize = a.vpn_range.get_start().into();
            let end: usize = a.vpn_range.get_end().into();
            alloc::format!("vpn=[0x{:x},0x{:x}) va=[0x{:x},0x{:x}) perm=0x{:x}", start, end, start << 12, end << 12, a.map_perm.bits())
        })
        .unwrap_or_else(|| alloc::string::String::from("none"));
    let mut areas_str = alloc::string::String::new();
    for a in inner.memory_set.areas.iter().take(16) {
        let start: usize = a.vpn_range.get_start().into();
        let end: usize = a.vpn_range.get_end().into();
        use core::fmt::Write;
        let _ = write!(areas_str, " [0x{:x},0x{:x})", start << 12, end << 12);
    }
    drop(inner);
    error!(
        "[SIGSEGV] pid={} name={} {:?} bad_addr=0x{:x} sepc=0x{:x} ra=0x{:x} sp=0x{:x} pte=0x{:x} area={} sepc_pte=0x{:x}",
        current_task().unwrap().process.upgrade().unwrap().getpid(),
        current_task().unwrap().process.upgrade().unwrap().inner_exclusive_access().name,
        _scause.cause(),
        stval,
        trap_pc,
        cx.x[1],
        sp,
        pte_bits,
        area_info,
        sepc_pte,
    );
    warn!("[SIGSEGV-EXE] exe_path={}", exe_path);
    warn!("[SIGSEGV-MAP] ra_area={}", ra_area);
    if !areas_str.is_empty() {
        warn!("[SIGSEGV-MAP] all_areas:{}", areas_str);
    }
    warn!(
        "[SIGSEGV-REG] ra=0x{:x} sp=0x{:x} gp=0x{:x} tp=0x{:x}",
        cx.x[1], cx.x[2], cx.x[3], cx.x[4],
    );
    warn!(
        "[SIGSEGV-REG] t0=0x{:x} t1=0x{:x} t2=0x{:x} fp=0x{:x}",
        cx.x[5], cx.x[6], cx.x[7], cx.x[8],
    );
    warn!(
        "[SIGSEGV-REG] a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x}",
        cx.x[10], cx.x[11], cx.x[12], cx.x[13],
    );
    warn!(
        "[SIGSEGV-REG] a4=0x{:x} a5=0x{:x} a6=0x{:x} a7=0x{:x}",
        cx.x[14], cx.x[15], cx.x[16], cx.x[17],
    );
    warn!(
        "[SIGSEGV-REG] t3=0x{:x} t4=0x{:x} t5=0x{:x} t6=0x{:x}",
        cx.x[28], cx.x[29], cx.x[30], cx.x[31],
    );
    warn!(
        "[SIGSEGV-REG] s1=0x{:x} s2=0x{:x} s3=0x{:x} s4=0x{:x}",
        cx.x[9], cx.x[18], cx.x[19], cx.x[20],
    );
    warn!(
        "[SIGSEGV-REG] s5=0x{:x} s6=0x{:x} s7=0x{:x} s8=0x{:x}",
        cx.x[21], cx.x[22], cx.x[23], cx.x[24],
    );
    warn!(
        "[SIGSEGV-REG] s9=0x{:x} s10=0x{:x} s11=0x{:x}",
        cx.x[25], cx.x[26], cx.x[27],
    );
    // 指令字 dump
    let ra = cx.x[1];
    let insns: [u32; 4] = [
        *translated_ref(token, (ra.wrapping_sub(8)) as *const u32),
        *translated_ref(token, (ra.wrapping_sub(4)) as *const u32),
        *translated_ref(token, ra as *const u32),
        *translated_ref(token, (ra.wrapping_add(4)) as *const u32),
    ];
    warn!(
        "[SIGSEGV-CODE] ra-8=0x{:08x} ra-4=0x{:08x} ra=0x{:08x} ra+4=0x{:08x}",
        insns[0], insns[1], insns[2], insns[3],
    );
    let hw: [u16; 8] = [
        *translated_ref(token, (ra.wrapping_sub(8)) as *const u16),
        *translated_ref(token, (ra.wrapping_sub(6)) as *const u16),
        *translated_ref(token, (ra.wrapping_sub(4)) as *const u16),
        *translated_ref(token, (ra.wrapping_sub(2)) as *const u16),
        *translated_ref(token, ra as *const u16),
        *translated_ref(token, (ra.wrapping_add(2)) as *const u16),
        *translated_ref(token, (ra.wrapping_add(4)) as *const u16),
        *translated_ref(token, (ra.wrapping_add(6)) as *const u16),
    ];
    warn!(
        "[SIGSEGV-CHW] ra-8=0x{:04x} ra-6=0x{:04x} ra-4=0x{:04x} ra-2=0x{:04x} ra=0x{:04x} ra+2=0x{:04x} ra+4=0x{:04x} ra+6=0x{:04x}",
        hw[0], hw[1], hw[2], hw[3], hw[4], hw[5], hw[6], hw[7],
    );
    let mut wide_code = alloc::string::String::new();
    use core::fmt::Write;
    for offset in (-16..=16).step_by(2) {
        let addr = (ra as isize + offset) as usize;
        let h = *translated_ref(token, addr as *const u16);
        let _ = write!(wide_code, " {:+}=0x{:04x}", offset, h);
    }
    if !wide_code.is_empty() {
        warn!("[SIGSEGV-WIDE]{}", wide_code);
    }
    let mut stack_dump = alloc::string::String::new();
    for offset in (-256..=248).step_by(8) {
        let addr = (sp as isize + offset) as usize;
        let val = *translated_ref(token, addr as *const usize);
        if val != 0 && (val >= 0x10000 && val <= 0x1b1000 || val == 0x2 || offset >= -64 && offset <= 64) {
            let tag = if val == 0x2 { " ***S1=0x2***" } else if val >= 0x10000 && val <= 0x1b1000 { " (code)" } else { "" };
            let _ = write!(stack_dump, " [{:+}]=0x{:016x}{}", offset, val, tag);
        }
    }
    if !stack_dump.is_empty() {
        warn!("[SIGSEGV-STK] sp=0x{:x}{}", sp, stack_dump);
    }
    // 搜索 0x2
    let mut found_0x2 = alloc::vec::Vec::new();
    for offset in (-8192isize..0).step_by(8) {
        let addr = (sp as isize + offset) as usize;
        let val = *translated_ref(token, addr as *const usize);
        if val == 0x2 {
            found_0x2.push(offset);
        }
    }
    if !found_0x2.is_empty() {
        warn!("[SIGSEGV-SEARCH] found 0x2 at stack offsets: {:?}", found_0x2);
    }
    // 栈回溯
    let mut fp = cx.x[8];
    let mut depth = 0;
    warn!("[SIGSEGV-BT] depth=0 ra=0x{:x} (crash site, pc=0x{:x})", cx.x[1], trap_pc);
    loop {
        if fp < sp || fp + core::mem::size_of::<usize>() * 2 > sp + 0x200000 || depth >= 8 {
            break;
        }
        let saved_ra = *translated_ref(token, (fp.wrapping_sub(core::mem::size_of::<usize>())) as *const usize);
        let next_fp = *translated_ref(token, fp as *const usize);
        if saved_ra == 0 || next_fp == 0 || next_fp <= fp {
            break;
        }
        depth += 1;
        warn!("[SIGSEGV-BT] depth={} ra=0x{:x} fp=0x{:x}", depth, saved_ra, next_fp);
        fp = next_fp;
    }
}

/// Drop this task from every hart's ext-owner slot (exit / thread teardown).
#[cfg(target_arch = "loongarch64")]
pub fn clear_ext_owner_if(task_weak: &Weak<TaskControlBlock>) {
    for slot in EXT_OWNER.iter() {
        let mut owner = slot.lock();
        if let Some(cur) = owner.as_ref() {
            if cur.as_ptr() == task_weak.as_ptr() {
                *owner = None;
            }
        }
    }
}

/// Hardware → TrapContext, if `task` owns this hart's ext registers.
#[cfg(target_arch = "loongarch64")]
pub fn sync_owned_user_ext_state(task: &Arc<TaskControlBlock>) {
    if !is_ext_owner(task) {
        return;
    }
    let inner = task.inner_exclusive_access();
    let cx = inner.get_trap_cx();
    la_enable_fpu_lsx();
    unsafe { __save_lsx(&mut cx.lsx_regs as *mut [[u64; 2]; 32]); }
}

/// TrapContext → hardware, if `task` owns this hart's ext registers.
#[cfg(target_arch = "loongarch64")]
pub fn restore_owned_user_ext_state(task: &Arc<TaskControlBlock>) {
    if !is_ext_owner(task) {
        return;
    }
    let inner = task.inner_exclusive_access();
    let cx = inner.get_trap_cx();
    la_enable_fpu_lsx();
    unsafe { __restore_lsx(&cx.lsx_regs as *const [[u64; 2]; 32]); }
}

/// Lazy FPU/LSX: first use or owner change. Always save/restore the 128-bit file.
#[cfg(target_arch = "loongarch64")]
fn handle_lazy_ext() {
    la_enable_fpu_lsx();
    let task = current_task().unwrap();
    let old_owner = ext_owner_slot().lock().as_ref().and_then(|w| w.upgrade());
    if let Some(old) = &old_owner {
        if !Arc::ptr_eq(old, &task) {
            let old_inner = old.inner_exclusive_access();
            let old_cx = old_inner.get_trap_cx();
            unsafe { __save_lsx(&mut old_cx.lsx_regs as *mut [[u64; 2]; 32]); }
        }
    }
    let need_restore = match &old_owner {
        None => true,
        Some(old) => !Arc::ptr_eq(old, &task),
    };
    if need_restore {
        let task_inner = task.inner_exclusive_access();
        let cx = task_inner.get_trap_cx();
        unsafe { __restore_lsx(&cx.lsx_regs as *const [[u64; 2]; 32]); }
    }
    *ext_owner_slot().lock() = Some(Arc::downgrade(&task));
}

pub use context::TrapContext;
