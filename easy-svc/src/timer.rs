//! Typed client for the coreland `timer` service (`IF_TIMER`).
//!
//! A downstream service obtains the `timer` endpoint from its startup page and
//! calls the safe methods below; no raw `ipc::call` / MR words are needed.
//!
//! ```ignore
//! use easyrt::safe::Endpoint;
//! use easy_svc::timer::TimerClient;
//!
//! let ep = Endpoint::from_slot(startup::cap_slot(3).unwrap()).unwrap();
//! let mut timer = TimerClient::new(ep);
//! let ns = timer.now_ns().unwrap();
//! ```

use crate::session::Reply;
use easyrt::safe::Endpoint;

/// Timer service opcodes (match `timer/src/lib.rs`).
pub const OP_NOW_NS: u32 = 1;
pub const OP_NOW_MS: u32 = 2;
pub const OP_SLEEP_MS: u32 = 3;
pub const OP_HZ: u32 = 4;

/// Typed client over a `timer` endpoint capability.
pub struct TimerClient {
    ep: Endpoint,
}

impl TimerClient {
    /// Wrap an endpoint capability granted as `IF_TIMER`.
    pub fn new(ep: Endpoint) -> TimerClient {
        TimerClient { ep }
    }

    fn call(&self, op: u32, arg: u64) -> Result<u64, u32> {
        let m = self.ep.call(op as u64, &[arg]);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Monotonic time in nanoseconds.
    pub fn now_ns(&self) -> Result<u64, u32> { self.call(OP_NOW_NS, 0) }

    /// Monotonic time in milliseconds.
    pub fn now_ms(&self) -> Result<u64, u32> { self.call(OP_NOW_MS, 0) }

    /// Timer tick rate in Hz.
    pub fn hz(&self) -> Result<u64, u32> { self.call(OP_HZ, 0) }

    /// Busy-wait `ms` milliseconds via the timer server.
    pub fn sleep_ms(&self, ms: u32) -> Result<(), u32> {
        self.call(OP_SLEEP_MS, ms as u64).map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// easyos extension: kernel-backed one-shot Notification timer (P1-2)
// ---------------------------------------------------------------------------
//
// The kernel extension `SYS_EXT_NTFN_TIMEOUT` arms a one-shot timer on a
// Notification cap: after `timeout_us` the kernel signals the notification
// with the cap's badge (exactly like a Send on that cap). A thread blocked in
// `e::wait(ntfn)` / `e::wait(ntfn)` wakes at the deadline, so sleeping needs
// neither a polling loop nor a timer server round trip.
//
// Usage (any server or client; the notification is created from the caller's
// boot untyped, armed, waited on, and deleted):
//
// ```ignore
// let nt = easy_svc::timer::NotificationTimer::new()?;
// nt.sleep_us(20_000)?;                 // 20 ms, one kernel wait
// ```
//
// The type is `!Send`-agnostic (a raw cap slot) and must be used by the task
// that owns its CSpace.

use easyrt as e;

/// A one-shot timer backed by a seL4 Notification capability.
pub struct NotificationTimer {
    /// Notification cap slot in this task's root CNode (0 = none).
    slot: u64,
}

impl NotificationTimer {
    /// Create a Notification from the task's boot untyped and mint a
    /// send/receive cap for it in the root CNode. Returns `Err(ENOMEM)` when
    /// no untyped is available or the retype fails.
    pub fn new() -> Result<NotificationTimer, u32> {
        unsafe {
            let slot = crate::caps::create_notification().map_err(|_| crate::errno::ENOMEM)?;
            // Re-type creates the cap with the default (all) rights; the cap
            // lives in the root CNode at `slot`.
            Ok(NotificationTimer { slot })
        }
    }

    /// Wrap an existing Notification cap slot (e.g. one granted by a manifest).
    pub const fn from_slot(slot: u64) -> NotificationTimer { NotificationTimer { slot } }

    /// Mint a badged cap of the Notification at `src_slot` (in the root
    /// CNode) and wrap it. Used to arm a timer on a notification owned by
    /// someone else (e.g. a futex waiter notification): the timer signal then
    /// carries `badge`, distinguishing it from a plain wake signal.
    pub fn badged_from(src_slot: u64, badge: u64) -> Result<NotificationTimer, u32> {
        if src_slot == 0 { return Err(crate::errno::EINVAL); }
        unsafe {
            let dest = crate::caps::alloc_slot();
            e::cnode_mint(dest, e::ROOT_DEPTH as u64, e::SELF_CNODE, src_slot, e::ROOT_DEPTH as u64,
                          e::CAP_READ | e::CAP_WRITE, badge, e::SELF_CNODE)
                .map_err(|_| crate::errno::EINVAL)?;
            Ok(NotificationTimer { slot: dest })
        }
    }

    /// The Notification capability slot.
    pub const fn slot(&self) -> u64 { self.slot }

    /// Arm the timer to fire after `timeout_us` microseconds (0 cancels).
    /// Returns the kernel's seL4 error code (0 = ok).
    pub fn arm(&self, timeout_us: u64) -> u64 {
        if self.slot == 0 { return e::SE_INVALID_CAPABILITY; }
        unsafe { e::ntfn_set_timeout(self.slot, timeout_us) }
    }

    /// Sleep for `timeout_us` microseconds: arm the notification and block in
    /// `Wait` until the kernel timer signals it. Returns Ok after the
    /// deadline, Err(e) on a kernel error.
    pub fn sleep_us(&self, timeout_us: u64) -> Result<u64, u32> {
        if self.slot == 0 { return Err(crate::errno::ENOMEM); }
        if timeout_us == 0 { return Ok(0); }
        let rc = self.arm(timeout_us);
        if rc != 0 { return Err(rc as u32); }
        // One blocking Wait on the notification; the kernel timer signal
        // wakes us at the deadline with the notification's badge.
        let badge = unsafe { e::wait(self.slot); e::last_badge() };
        Ok(badge)
    }

    /// Sleep for `ms` milliseconds.
    pub fn sleep_ms(&self, ms: u32) -> Result<u64, u32> {
        self.sleep_us(ms as u64 * 1000)
    }

    /// Cancel a pending timer (0 timeout).
    pub fn cancel(&self) { let _ = self.arm(0); }
}

impl Drop for NotificationTimer {
    fn drop(&mut self) {
        if self.slot != 0 {
            unsafe {
                // Cancel the kernel timer first, then delete the cap.
                let _ = e::ntfn_set_timeout(self.slot, 0);
                let _ = e::cnode_delete(self.slot, e::ROOT_DEPTH as u64);
            }
            self.slot = 0;
        }
    }
}
