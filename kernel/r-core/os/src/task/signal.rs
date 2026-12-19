//! Signal flags and function for convert signal flag to integer & string
//!
//! Bit layout matches Linux/glibc `sigset_t`: signal number N occupies bit (N-1).

use bitflags::*;

/// Signal flags size
pub const SIGSET_SIZE: usize = core::mem::size_of::<u64>();

bitflags! {
    /// Signal flags (Linux sigset_t layout: signal N -> bit N-1)
    pub struct SignalFlags: u64 {
        /// Hang up
        const SIGHUP    = 1 << 0;
        /// Interrupt
        const SIGINT    = 1 << 1;
        /// Quit
        const SIGQUIT   = 1 << 2;
        /// Illegal instruction
        const SIGILL    = 1 << 3;
        /// Trace trap
        const SIGTRAP   = 1 << 4;
        /// Abort
        const SIGABRT   = 1 << 5;
        /// Bus error
        const SIGBUS    = 1 << 6;
        /// Floating point exception
        const SIGFPE    = 1 << 7;
        /// Kill a program
        const SIGKILL   = 1 << 8;
        /// User defined signal
        const SIGUSR1   = 1 << 9;
        /// Segmentation fault
        const SIGSEGV   = 1 << 10;
        /// User defined signal
        const SIGUSR2   = 1 << 11;
        /// Undefined pipe written error
        const SIGPIPE   = 1 << 12;
        /// From alarm clock
        const SIGALRM   = 1 << 13;
        /// Software kill
        const SIGTERM   = 1 << 14;
        /// Processor stack fault
        const SIGSTKFLT = 1 << 15;
        /// Child process stop
        const SIGCHLD   = 1 << 16;
        /// Continue the child process
        const SIGCONT   = 1 << 17;
        /// Wait until next SIGCONT (other)
        const SIGSTOP   = 1 << 18;
        /// Wait until next SIGCONT (terminal)
        const SIGTSTP   = 1 << 19;
        /// Wait until next SIGCONT (background job read)
        const SIGTTIN   = 1 << 20;
        /// Wait until next SIGCONT (background job write)
        const SIGTTOU   = 1 << 21;
        /// Urgent error from socket
        const SIGURG    = 1 << 22;
        /// CPU time limit
        const SIGXCPU   = 1 << 23;
        /// Filesize limit
        const SIGXFSZ   = 1 << 24;
        /// Virtual alarm
        const SIGVTALRM = 1 << 25;
        /// Profiling alarm
        const SIGPROF   = 1 << 26;
        /// Window size
        const SIGWINCH  = 1 << 27;
        /// IO
        const SIGIO     = 1 << 28;
        /// Power error
        const SIGPWR    = 1 << 29;
        /// Bad system call
        const SIGSYS    = 1 << 30;
        /// Cancel thread
        const SIGCANCEL = 1 << 31;
        /// Multi-threads sync
        const SIGSETXID = 1 << 32;
        ///
        const SIGRTMIN  = 1 << 33;
        ///
        const SIGRTMIN1 = 1 << 34;
        ///
        const SIGRTMIN2 = 1 << 35;
        ///
        const SIGRTMIN3 = 1 << 36;
        ///
        const SIGRTMIN4 = 1 << 37;
        ///
        const SIGRTMIN5 = 1 << 38;
        ///
        const SIGRTMIN6 = 1 << 39;
        ///
        const SIGRTMIN7 = 1 << 40;
        ///
        const SIGRTMIN8 = 1 << 41;
        ///
        const SIGRTMIN9 = 1 << 42;
        ///
        const SIGRTMIN10= 1 << 43;
        ///
        const SIGRTMIN11= 1 << 44;
        ///
        const SIGRTMIN12= 1 << 45;
        ///
        const SIGRTMIN13= 1 << 46;
        ///
        const SIGRTMIN14= 1 << 47;
        ///
        const SIGRTMIN15= 1 << 48;
        ///
        const SIGRTMAX14= 1 << 49;
        ///
        const SIGRTMAX13= 1 << 50;
        ///
        const SIGRTMAX12= 1 << 51;
        ///
        const SIGRTMAX11= 1 << 52;
        ///
        const SIGRTMAX10= 1 << 53;
        ///
        const SIGRTMAX9 = 1 << 54;
        ///
        const SIGRTMAX8 = 1 << 55;
        ///
        const SIGRTMAX7 = 1 << 56;
        ///
        const SIGRTMAX6 = 1 << 57;
        ///
        const SIGRTMAX5 = 1 << 58;
        ///
        const SIGRTMAX4 = 1 << 59;
        ///
        const SIGRTMAX3 = 1 << 60;
        ///
        const SIGRTMAX2 = 1 << 61;
        ///
        const SIGRTMAX1 = 1 << 62;
        /// Signal 64
        const SIGRTMAX  = 1 << 63;
    }
}

/// `sigaction` SA_RESTART
pub const SA_RESTART: usize = 0x10000000;
/// `sigaction` SA_NODEFER
pub const SA_NODEFER: usize = 0x40000000;

/// Linux kernel RT range: 32..=64
pub const RT_SIG_MIN: usize = 32;
pub const RT_SIG_MAX: usize = 64;
/// Slots for signum 32..=64
pub const RT_PENDING_SLOTS: usize = RT_SIG_MAX - RT_SIG_MIN + 1;
/// Per-signo RT queue counts
pub type RtPending = [u16; RT_PENDING_SLOTS];

/// Real-time signals: 32..=64
pub fn is_rt_signal(signum: usize) -> bool {
    signum >= RT_SIG_MIN && signum <= RT_SIG_MAX
}

fn rt_index(signum: usize) -> Option<usize> {
    if is_rt_signal(signum) {
        Some(signum - RT_SIG_MIN)
    } else {
        None
    }
}

/// Signal N occupies bit N-1
pub fn signal_bit(signum: usize) -> SignalFlags {
    SignalFlags::from_bits_truncate(1u64 << (signum.saturating_sub(1)))
}

/// SIGKILL / SIGSTOP cannot be blocked; always visible at delivery.
/// Synchronous faults are made deliverable by `force_sync_signal` at generation,
/// not by ignoring the mask here (or `kill(SIGSEGV)` while blocked would be fatal).
pub fn force_signal_mask() -> SignalFlags {
    SignalFlags::SIGKILL | SignalFlags::SIGSTOP
}

/// Kernel-generated synchronous faults
#[allow(dead_code)]
pub fn fault_signal_mask() -> SignalFlags {
    SignalFlags::SIGILL | SignalFlags::SIGTRAP | SignalFlags::SIGBUS
        | SignalFlags::SIGFPE | SignalFlags::SIGSEGV | SignalFlags::SIGSYS
}

/// Linux default disposition (Stop folded into Terminate, Continue into Ignore)
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SignalDefaultAction {
    Ignore,
    Terminate,
}

/// Default action for signal number N
pub fn signal_default_action(signum: usize) -> SignalDefaultAction {
    match signum {
        17 | 18 | 23 | 28 => SignalDefaultAction::Ignore, // CHLD, CONT, URG, WINCH
        _ => SignalDefaultAction::Terminate,
    }
}

/// Queue a signal: standard signals set a bit; RT signals increment a per-signo count.
pub fn enqueue_signal(signals: &mut SignalFlags, rt_pending: &mut RtPending, flag: SignalFlags) {
    if flag.is_empty() {
        return;
    }
    let signum = flag.bits().trailing_zeros() as usize + 1;
    if let Some(idx) = rt_index(signum) {
        rt_pending[idx] = rt_pending[idx].saturating_add(1);
    }
    *signals |= flag;
}

/// Dequeue one instance. RT keeps the bit set until its count hits 0.
pub fn dequeue_signal(signals: &mut SignalFlags, rt_pending: &mut RtPending, signum: usize) -> bool {
    let flag = signal_bit(signum);
    if (*signals & flag).is_empty() {
        return false;
    }
    if let Some(idx) = rt_index(signum) {
        if rt_pending[idx] > 0 {
            rt_pending[idx] -= 1;
        }
        if rt_pending[idx] == 0 {
            *signals &= !flag;
        }
    } else {
        *signals &= !flag;
    }
    true
}

/// Sum of queued real-time signals
pub fn rt_pending_total(rt_pending: &RtPending) -> usize {
    rt_pending.iter().map(|&c| c as usize).sum()
}
