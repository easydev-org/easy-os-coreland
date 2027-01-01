//! ABI personality abstraction: the boundary between the generic runtime and
//! a lator's guest ABI.
//!
//! `easy-abirt` owns the mechanism (address spaces, frames, tasks, fault
//! endpoint, timers, handle/wait tables). A lator supplies a [`Personality`]
//! type describing what a delegated syscall, a page fault and a wait mean for
//! its ABI. The runtime drives the fault-endpoint loop (`recvv` / `reply` /
//! `reply_recv_regs` / the notification timer) and calls the personality for
//! each event.
//!
//! A personality is a zero-sized marker type with associated functions over
//! the lator's own state (`Self::State`), so a lator keeps its existing state
//! layout (e.g. `Vec<Proc>` for unixulator) instead of being forced into a
//! fixed runtime struct:
//!
//! ```ignore
//! struct Linux;
//! impl easy_abirt::Personality for Linux {
//!     type State = Vec<Proc>;
//!     fn syscall(st: &mut Vec<Proc>, tid: u64, nr: u64, args: &[u64; 6]) -> Outcome { ... }
//!     fn fault(_st: &mut Vec<Proc>, ev: FaultEvent) -> FaultAction { ... }
//! }
//! ```
//!
//! The runtime's [`EventLoop`] owns the fault endpoint and the bound timer
//! notification; the lator calls `recv`/`wait_msg` to get the next event and
//! replies with `reply`/`reply_recv`.

use crate::fault::{FaultAction, FaultEvent};

/// One event delivered by the runtime to the personality.
#[derive(Clone, Copy, Debug)]
pub enum Event {
    /// A delegated syscall (seL4 UnknownSyscall fault, P0-1). `nr` is the
    /// guest syscall number (arch-specific register), `args` the six argument
    /// words in the guest's calling convention.
    Syscall { nr: u64, args: [u64; 6] },
    /// A page fault (VM fault) on `addr` (page aligned).
    PageFault(FaultEvent),
    /// A user exception (illegal instruction, breakpoint, divide error...).
    UserException { vector: u64, pc: u64 },
    /// A capability fault (bad CPtr in a syscall argument).
    CapFault { cptr: u64 },
    /// A timeout fault (MCS timeout endpoint).
    Timeout { pc: u64 },
}

/// How the lator's `syscall` handler ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Syscall finished; resume the guest with this return value.
    Done(i64),
    /// The guest must block (futex, read on empty pipe, wait4...): the lator
    /// saved the reply token itself and the runtime must not reply yet.
    Parked,
    /// The guest thread exited / was killed; the runtime reaps it.
    Exited(i32),
    /// Re-run the fault handler (e.g. after fixing a faulting instruction).
    Retry,
}

/// A lator's guest ABI: the decisions the runtime cannot make for it.
///
/// `State` is the lator's whole guest state (its process/thread table). All
/// methods are associated functions over `State`, so the lator is not forced
/// into a fixed struct; defaults cover the common Unix-like behaviour.
pub trait Personality {
    /// The lator's guest state (processes, threads, address spaces, tables).
    type State;

    /// Dispatch a delegated syscall `nr` with six argument words for guest
    /// thread `tid`. `Outcome::Done(v)` resumes the thread with return value
    /// `v`; `Parked` means the handler already saved the reply and parked the
    /// thread.
    fn syscall(state: &mut Self::State, tid: u64, nr: u64, args: &[u64; 6]) -> Outcome;

    /// Decide what a page fault means (SIGSEGV / STATUS_ACCESS_VIOLATION /
    /// guard / demand-page).
    fn fault(_state: &mut Self::State, ev: FaultEvent) -> FaultAction {
        crate::fault::vma_fault_action(0, true, ev.is_write)
    }

    /// Handle a user exception (default: kill the thread).
    fn user_exception(_state: &mut Self::State, _tid: u64, _vector: u64, _pc: u64) -> Outcome {
        Outcome::Exited(-4)
    }

    /// Handle a capability fault (default: kill the thread).
    fn cap_fault(_state: &mut Self::State, _tid: u64, _cptr: u64) -> Outcome {
        Outcome::Exited(-11)
    }

    /// Earliest finite parked deadline in milliseconds, or `None` when there
    /// is no parked waiter with a timer. `Some(None)` is never returned; use
    /// `parked_deadline_ms()` = None for "nothing parked with a deadline".
    fn parked_deadline_ms(_state: &mut Self::State) -> Option<u64> { None }

    /// True when the personality has parked waiters at all (timer or external
    /// input source): the runtime then runs the timer-armed parked loop.
    fn has_parked(_state: &mut Self::State) -> bool { false }

    /// Wake waiters whose deadline expired (timer fired). Returns true when
    /// at least one waiter was resumed.
    fn on_timer(_state: &mut Self::State) -> bool { false }

    /// Wake waiters whose condition became true (pipe write, socket read,
    /// child exit...). Returns true when something was woken.
    fn poll_waiters(_state: &mut Self::State) -> bool { false }

    /// Called when a guest thread/process exits so the personality can release
    /// its handles and wake waiters.
    fn on_exit(_state: &mut Self::State, _tid: u64, _code: i32) {}
}

/// Fault-endpoint event classification shared by all lators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    PageFault,
    UserException,
    Syscall,
    CapFault,
    Timeout,
    Unknown,
}

/// Classify a fault-message `kind` word using the lator's ABI constants
/// (they differ per ABI).
pub fn classify_fault(kind: u64, k_page: u64, k_user: u64, k_syscall: u64, k_cap: u64, k_timeout: u64) -> FaultKind {
    if kind == k_page { FaultKind::PageFault }
    else if kind == k_user { FaultKind::UserException }
    else if kind == k_syscall { FaultKind::Syscall }
    else if kind == k_cap { FaultKind::CapFault }
    else if kind == k_timeout { FaultKind::Timeout }
    else { FaultKind::Unknown }
}

/// The runtime's fault-endpoint loop skeleton: owns the fault endpoint id, the
/// bound notification timer and the timer-armed receive.
pub struct EventLoop {
    /// Fault endpoint cap slot.
    pub ep: u64,
    /// Fault endpoint object id (for `SYS_RECV`).
    pub ep_id: u64,
    /// True when the kernel notification timer (P1-2) is available.
    pub have_timer: bool,
}

impl EventLoop {
    /// Create the fault endpoint + bind the timer notification. `create_ep`
    /// and `ep_objid` are the lator's endpoint helpers.
    pub fn new(rights: u8, create_ep: fn(u8) -> Option<usize>, ep_objid: fn(usize) -> Option<u64>) -> Option<EventLoop> {
        let ep = create_ep(rights)?;
        let ep_id = ep_objid(ep)?;
        let have_timer = crate::timer::init().is_some();
        Some(EventLoop { ep: ep as u64, ep_id, have_timer })
    }

    /// Block for the next fault-endpoint message without arming the timer.
    pub fn wait_msg(&mut self, out: &mut [u64], recvv: fn(u64, &mut [u64]) -> usize) -> usize {
        recvv(self.ep_id, out)
    }

    /// Block for the next fault-endpoint message. With the timer available and
    /// a parked deadline `wait_ms`, arms the bound notification so a timer
    /// signal cancels the receive; returns `(n, timer_woke)`.
    pub fn recv(&mut self, out: &mut [u64], wait_ms: Option<u64>, recvv: fn(u64, &mut [u64]) -> usize) -> (usize, bool) {
        if self.have_timer {
            if let Some(ms) = wait_ms { let _ = crate::timer::arm_us(ms.saturating_mul(1000).max(1)); }
            let n = recvv(self.ep_id, out);
            let woke = crate::timer::take_woke();
            if wait_ms.is_some() { let _ = crate::timer::arm_us(0); }
            if woke { return (0, true); }
            (n, false)
        } else {
            (recvv(self.ep_id, out), false)
        }
    }

    /// Reply to the current event and receive the next one in a single
    /// `SYS_REPLY_RECV` (the lator's `reply_recv_regs`), returning the next
    /// message length (`usize::MAX` when the endpoint is gone).
    pub fn reply_recv(&mut self, out: &mut [u64], regs: &[u64],
                      reply_recv: fn(u64, u64, &mut [u64], &[u64]) -> usize) -> usize {
        reply_recv(self.ep_id, 0, out, regs)
    }
}
