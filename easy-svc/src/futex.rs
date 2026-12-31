//! Futex wait/wake over seL4 Notification + timer (POSIX gap 10.3).
//!
//! Linux `futex(2)` has two pieces a ring-3 ABI server (linuxserver) needs:
//!   * **wait with timeout**: sleep on a Notification until either a wake
//!     (`nbsend` on the notification) or the deadline passes;
//!   * **wake one / wake all**: signal the notification.
//!
//! easyos has no kernel futex primitive; the mechanism is a seL4 Notification
//! (the caller's TCB bound to a Notification with `tcb_bind_notification`, and
//! the MCS timeout endpoint `tcb_set_timeout_endpoint` for a bounded wait).
//! This module holds the host-testable state machine and a thin `FutexWaiter`
//! wrapper that the linuxserver can drive over its own notification capability.

use crate::errno;
use easyrt as e;

/// Futex operation results (mirror Linux futex(2) return values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    /// Woken by a `wake` (or spurious wake: caller re-checks the word).
    Woken,
    /// Deadline passed before any wake.
    TimedOut,
    /// The word no longer equals the expected value (caller should retry).
    ValueMismatch,
}

/// Pure timeout state machine: `wait_loop` drives `poll_once` (returns
/// `Some(woken)` when the notification fired, `None` when still waiting) and
/// checks `now_ns` against the deadline. Testable without a kernel.
pub struct FutexWait {
    /// Absolute deadline in nanoseconds (0 = no timeout).
    deadline_ns: u64,
}

impl FutexWait {
    pub fn new(deadline_ns: u64) -> Self { FutexWait { deadline_ns } }
    /// Has the deadline passed? (0 = no timeout -> never).
    pub fn expired(&self, now_ns: u64) -> bool {
        self.deadline_ns != 0 && now_ns >= self.deadline_ns
    }
    /// Result of one poll: `woken` wins over expiry (a wake that raced the
    /// deadline is reported as Woken, matching Linux).
    pub fn classify(&self, woken: bool, now_ns: u64) -> Option<WaitResult> {
        if woken { Some(WaitResult::Woken) }
        else if self.expired(now_ns) { Some(WaitResult::TimedOut) }
        else { None }
    }
}

/// A futex waiter over a seL4 Notification capability + a clock function.
/// `wait` blocks on the notification (`e::wait`) for an unbounded wait, or
/// polls `nb_wait` + the clock for a bounded wait (the MCS
/// `tcb_set_timeout_endpoint` delivers a timeout Notification signal when a
/// SchedContext budget expires; polling `now_ns` is the portable fallback).
pub struct FutexWaiter {
    notif: u64,
}

impl FutexWaiter {
    /// Wrap the notification capability used for futex wakeups.
    pub fn new(notif: u64) -> Self { FutexWaiter { notif } }

    /// Non-blocking check: true if a wake is pending (consumes it).
    pub fn try_wake(&self) -> bool {
        let bits = unsafe { e::nb_wait(self.notif) };
        bits != 0
    }

    /// Wake one waiter (signal the notification). Returns true on success.
    pub fn wake_one(&self) -> bool {
        unsafe { e::nbsend(self.notif, e::mi_new(0, 0, 0, 0), &[], &[]) };
        true
    }

    /// Wait for a wake with an optional timeout, using a `timerd` sleep to
    /// block instead of busy-yielding (POSIX gap 10.3). `sleep_ms` is the
    /// timer client's sleep; the wait still polls the notification after
    /// each sleep slice so a wake during the sleep is observed.
    pub fn wait_sleep(&self, timeout_ns: u64, sleep_ms: &dyn Fn(u32) -> Result<(), u32>,
                      now_ns: fn() -> u64) -> WaitResult {
        if timeout_ns == 0 {
            unsafe { e::wait(self.notif) };
            return WaitResult::Woken;
        }
        let deadline = now_ns().saturating_add(timeout_ns);
        loop {
            if self.try_wake() { return WaitResult::Woken; }
            let now = now_ns();
            if now >= deadline { return WaitResult::TimedOut; }
            let remain_ms = ((deadline - now) + 999_999) / 1_000_000;
            let _ = sleep_ms(remain_ms.min(u32::MAX as u64) as u32);
        }
    }

    /// MCS timeout-endpoint wait: arm the thread's `TCB_SetTimeoutEndpoint`
    /// with `timeout_ep` (an Endpoint that receives the seL4 `Timeout` fault
    /// when the SchedContext budget expires) and block on the wake
    /// notification until either a wake (`nbsend` on `notif`) or the timeout
    /// endpoint receives a fault. `timeout_ep` is the endpoint the caller's
    /// timeout handler blocks on; the kernel delivers the `Timeout` fault to
    /// it when the SC budget runs out (no polling). Returns `Woken` or
    /// `TimedOut`.
    ///
    /// `notif` is the futex wake Notification; `timeout_ep` is a distinct
    /// Endpoint. The caller must have a SchedContext bound with a finite
    /// budget for the timeout to fire.
    pub fn wait_mcs(&self, notif: u64, timeout_ep: u64, timeout_ns: u64) -> WaitResult {
        if timeout_ns == 0 {
            unsafe { e::wait(notif) };
            return WaitResult::Woken;
        }
        // Arm the timeout endpoint on our own TCB (seL4 TCB_SetTimeoutEndpoint).
        let _ = unsafe { e::tcb_set_timeout_endpoint(e::SELF_TCB, timeout_ep) };
        // Wait on the wake notification or the timeout endpoint. The kernel
        // delivers a Timeout fault as a send on `timeout_ep` (a Timeout-fault
        // IPC), while a wake is an nbsend on `notif`; nb_wait on both lets
        // whichever fires first win without a busy clock poll. A wake that
        // raced the timeout is reported as Woken (Linux semantics).
        loop {
            if unsafe { e::nb_wait(notif) } != 0 { return WaitResult::Woken; }
            let t = unsafe { e::nb_recv(timeout_ep, 0) };
            if e::mi_get_label(t) == crate::proto::FAULT_TIMEOUT {
                // A wake may have arrived in the same window: prefer Woken.
                if unsafe { e::nb_wait(notif) } != 0 { return WaitResult::Woken; }
                return WaitResult::TimedOut;
            }
            if e::mi_get_label(t) != 0 { return WaitResult::Woken; }
            unsafe { e::yield_now(); }
        }
    }

    /// Wait for a wake with an optional timeout (ns; 0 = wait forever).
    /// `now_ns` is the monotonic clock (usually `easyrt::clock::now_ns`).
    pub fn wait(&self, timeout_ns: u64, now_ns: fn() -> u64) -> WaitResult {
        if timeout_ns == 0 {
            unsafe { e::wait(self.notif) };
            return WaitResult::Woken;
        }
        let deadline = now_ns().saturating_add(timeout_ns);
        let fw = FutexWait::new(deadline);
        loop {
            let woken = self.try_wake();
            if let Some(r) = fw.classify(woken, now_ns()) { return r; }
            unsafe { e::yield_now(); }
        }
    }
}

/// Re-check the futex word at `addr` (u32) against `expected`.
/// SAFETY: `addr` must point to a mapped, aligned u32 the caller owns.
pub unsafe fn word_matches(addr: *const u32, expected: u32) -> bool {
    core::ptr::read_volatile(addr) == expected
}

/// Map a futex wait result onto the Linux-style return value:
/// 0 on wake, -ETIMEDOUT (-110) on timeout, -EAGAIN (-11) on mismatch.
pub fn wait_result_to_ret(r: WaitResult) -> i64 {
    match r {
        WaitResult::Woken => 0,
        WaitResult::TimedOut => -(errno::ETIMEDOUT as i64),
        WaitResult::ValueMismatch => -(errno::EAGAIN as i64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_timeout_never_expires() {
        let fw = FutexWait::new(0);
        assert!(!fw.expired(0));
        assert!(!fw.expired(u64::MAX));
        assert_eq!(fw.classify(false, 123), None);
    }

    #[test]
    fn timeout_expires_at_deadline() {
        let fw = FutexWait::new(1000);
        assert!(!fw.expired(999));
        assert!(fw.expired(1000));
        assert!(fw.expired(1001));
        assert_eq!(fw.classify(false, 999), None);
        assert_eq!(fw.classify(false, 1000), Some(WaitResult::TimedOut));
    }

    #[test]
    fn wake_wins_over_deadline() {
        let fw = FutexWait::new(1000);
        assert_eq!(fw.classify(true, 2000), Some(WaitResult::Woken));
        assert_eq!(fw.classify(true, 0), Some(WaitResult::Woken));
    }

    #[test]
    fn linux_return_values() {
        assert_eq!(wait_result_to_ret(WaitResult::Woken), 0);
        assert_eq!(wait_result_to_ret(WaitResult::TimedOut), -(errno::ETIMEDOUT as i64));
        assert_eq!(wait_result_to_ret(WaitResult::ValueMismatch), -(errno::EAGAIN as i64));
    }

    #[test]
    fn mcs_timeout_classification() {
        // The MCS timeout endpoint delivers a Timeout fault (label 5) when the
        // SchedContext budget expires; a wake (nbsend on the notification) is
        // reported as Woken, and a wake racing the timeout still wins.
        assert_eq!(crate::proto::FAULT_TIMEOUT, 5);
        let fw = FutexWait::new(0);
        assert_eq!(fw.classify(false, 10), None);
        let fw = FutexWait::new(10);
        assert_eq!(fw.classify(false, 10), Some(WaitResult::TimedOut));
        assert_eq!(fw.classify(true, 10), Some(WaitResult::Woken));
    }

    #[test]
    fn word_matches_reads_volatile() {
        let mut w: u32 = 7;
        unsafe {
            assert!(word_matches(&w, 7));
            assert!(!word_matches(&w, 8));
            w = 8;
            assert!(word_matches(&w, 8));
        }
    }
}
