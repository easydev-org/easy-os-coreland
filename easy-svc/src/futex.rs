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

    /// Wait for a wake with an optional timeout using the easyos kernel
    /// notification timer (`SYS_EXT_NTFN_TIMEOUT`, P1-2), one blocking Wait
    /// with no polling. `timer` is a `NotificationTimer` on the same
    /// notification object as `self.notif`, minted with badge `TIMER_BADGE`
    /// (1) so the Wait result is unambiguous: badge `TIMER_BADGE` means the
    /// timer fired (TimedOut), any other badge (e.g. 0 from a plain wake
    /// nbsend) means Woken. A wake that raced the timer wins (badge != timer).
    pub fn wait_notif(&self, timeout_ns: u64, timer: &crate::timer::NotificationTimer) -> WaitResult {
        if timeout_ns == 0 {
            unsafe { e::wait(self.notif) };
            return WaitResult::Woken;
        }
        let timeout_us = ((timeout_ns + 999) / 1000).max(1);
        let rc = timer.arm(timeout_us);
        if rc != 0 { return WaitResult::Woken; }
        let _ = unsafe { e::wait(self.notif) };
        let badge = e::last_badge();
        if badge == Self::TIMER_BADGE { WaitResult::TimedOut } else { WaitResult::Woken }
    }

    /// Badge used on the timer-arming copy of a waiter notification.
    pub const TIMER_BADGE: u64 = 1;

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

/// SCM_RIGHTS-style capability passing (POSIX gap 10.5, cross-zone cap
/// transfer). A Unix socket `sendmsg` with `SCM_RIGHTS` carries one or more
/// file descriptors; on easyos each fd is a capability (e.g. a Frame cap for a
/// shared mapping, or an endpoint). seL4 transfers capabilities as extra caps
/// on an IPC (`call_with_caps`/`reply_caps`), installed into the receiver's
/// receive slot(s). This module holds the host-testable state machine and the
/// wire helpers:
///   * [`ScmRights::pack`] encodes a list of capability slot ids into MR words
///     (the receiver resolves each slot against its own CSpace);
///   * [`ScmRights::unpack`] decodes the received words back to slot ids;
///   * [`ScmRights::take_one`] pops the next fd (SCM_RIGHTS delivers fds in
///     order; the receiver installs each into its fd table);
///   * [`ScmRights::from_frame`] / [`ScmRights::frame_cap`] carry the shared
///     Frame capability of an `easy-svc::filemap::FileMap` (zero-copy shared
///     mapping across processes).
///
/// The actual seL4 capability transfer is the caller's IPC (`reply_caps` with
/// `caps = &[slot]`); this type only encodes/decodes the fd list.
pub struct ScmRights {
    fds: [u64; MAX_SCM_FDS],
    n: usize,
}

/// Maximum fds in one SCM_RIGHTS message (seL4 `MSG_MAX_EXTRA_CAPS` = 3 extra
/// caps per IPC; a larger list is sent in several messages).
pub const MAX_SCM_FDS: usize = 3;

impl ScmRights {
    pub const fn new() -> Self { ScmRights { fds: [0; MAX_SCM_FDS], n: 0 } }

    /// Append one fd (capability slot id). Returns false when the list is full.
    pub fn push(&mut self, fd: u64) -> bool {
        if self.n >= MAX_SCM_FDS { return false; }
        self.fds[self.n] = fd;
        self.n += 1;
        true
    }

    /// Pop the next fd in order (SCM_RIGHTS delivery order).
    pub fn take_one(&mut self) -> Option<u64> {
        if self.n == 0 { return None; }
        let v = self.fds[0];
        for i in 1..self.n { self.fds[i - 1] = self.fds[i]; }
        self.n -= 1;
        Some(v)
    }

    pub fn len(&self) -> usize { self.n }
    pub fn is_empty(&self) -> bool { self.n == 0 }

    /// Encode the fd list into MR words: word0 = count, word1.. = fd slot ids.
    /// Returns the number of words written (1 + n).
    pub fn pack(&self, out: &mut [u64]) -> usize {
        if out.is_empty() { return 0; }
        out[0] = self.n as u64;
        let k = self.n.min(out.len() - 1);
        for i in 0..k { out[1 + i] = self.fds[i]; }
        k + 1
    }

    /// Decode MR words produced by `pack`. A count larger than the buffer or
    /// than `MAX_SCM_FDS` is clamped to the available words (the sender must
    /// split larger lists into several messages).
    pub fn unpack(words: &[u64]) -> ScmRights {
        let mut r = ScmRights::new();
        if words.is_empty() { return r; }
        let n = (words[0] as usize).min(words.len() - 1).min(MAX_SCM_FDS);
        for i in 0..n { r.push(words[1 + i]); }
        r
    }

    /// Carry the shared Frame capability of a `FileMap` (zero-copy mapping).
    pub fn from_frame(frame_cap: u64) -> ScmRights {
        let mut r = ScmRights::new();
        r.push(frame_cap);
        r
    }
    /// The first fd when it is a Frame capability (or 0).
    pub fn frame_cap(&self) -> u64 { if self.n > 0 { self.fds[0] } else { 0 } }
}
impl Default for ScmRights { fn default() -> Self { Self::new() } }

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
    fn scm_rights_pack_unpack_roundtrip() {
        let mut r = ScmRights::new();
        assert!(r.push(7));
        assert!(r.push(9));
        assert_eq!(r.len(), 2);
        let mut w = [0u64; 4];
        let n = r.pack(&mut w);
        assert_eq!(n, 3);
        assert_eq!(w[0], 2);
        let mut d = ScmRights::unpack(&w[..n]);
        assert_eq!(d.take_one(), Some(7));
        assert_eq!(d.take_one(), Some(9));
        assert_eq!(d.take_one(), None);
        assert!(d.is_empty());
        // Full list (MAX_SCM_FDS = 3 extra caps per IPC).
        let mut f = ScmRights::new();
        assert!(f.push(1)); assert!(f.push(2)); assert!(f.push(3));
        assert!(!f.push(4));
        let mut w2 = [0u64; 8];
        let n2 = f.pack(&mut w2);
        assert_eq!(n2, 4);
        let d2 = ScmRights::unpack(&w2[..n2]);
        assert_eq!(d2.len(), 3);
        // Oversized count is clamped to the available words.
        let bad = [9u64, 5, 6];
        let d3 = ScmRights::unpack(&bad);
        assert_eq!(d3.len(), 2);
        // Frame capability carry (zero-copy shared mapping).
        let fm = ScmRights::from_frame(0x44);
        assert_eq!(fm.frame_cap(), 0x44);
        assert_eq!(fm.len(), 1);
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
