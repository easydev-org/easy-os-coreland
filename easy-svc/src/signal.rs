//! POSIX signal queue + cross-zone delivery authorization (POSIX gap 10.4).
//!
//! The kernel provides fault endpoints / Notifications (a thread's `fault_ep`
//! and bound notification); signals are a userland queue. This module holds
//! the host-testable queue state machine and the cross-zone authorization
//! helper:
//!
//!   * [`SignalSet`] — a thread's pending signal bitmask (64 signals) with
//!     `raise`, `take`, `pending`, `is_pending` (the classic POSIX
//!     pending-set semantics: a signal already pending is not queued twice);
//!   * [`SignalAction`] — `Default` / `Ignore` / `Handler(addr)`;
//!   * [`SignalTable`] — per-process action table + pending mask, the state a
//!     linuxserver keeps per thread group;
//!   * [`SignalAuth`] — cross-zone delivery authorization: a signal from zone
//!     `from` to zone `to` is allowed when `from == to` or when the `zoned`
//!     cross-zone edge (`OP_CHECK_EDGE`) exists; the trait lets host tests
//!     mock the query and ring 3 call `zoned`.
//!
//! Wire helper: `kill` on a foreign zone carries the sender's zone and the
//! target zone; the server asks `zoned OP_CHECK_EDGE(from, to)` before
//! delivering (the same policy as SCM_RIGHTS capability passing).

#![allow(dead_code)]

use crate::errno;

/// Number of POSIX signals represented (1..=64; bit 0 unused).
pub const NSIG: usize = 64;

/// A thread's / process's pending signal bitmask (bit `s` = signal `s`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SignalSet(pub u64);

impl SignalSet {
    pub const fn new() -> Self { SignalSet(0) }

    /// `raise(sig)`: mark `sig` pending. Returns false when `sig` is out of
    /// range (1..=63) or already pending (POSIX: a pending signal is not
    /// queued again).
    pub fn raise(&mut self, sig: u32) -> bool {
        if sig == 0 || sig as usize >= NSIG { return false; }
        let bit = 1u64 << sig;
        if self.0 & bit != 0 { return false; }
        self.0 |= bit;
        true
    }

    /// `sigpending`: is `sig` pending?
    pub fn is_pending(&self, sig: u32) -> bool {
        sig != 0 && (sig as usize) < NSIG && (self.0 & (1u64 << sig)) != 0
    }

    /// `sigtimedwait`/`sigwait`: take the lowest pending signal (clears it).
    pub fn take(&mut self) -> Option<u32> {
        if self.0 == 0 { return None; }
        let sig = self.0.trailing_zeros();
        self.0 &= !(1u64 << sig);
        Some(sig)
    }

    /// Mask of pending signals.
    pub fn pending(&self) -> u64 { self.0 }
    pub fn is_empty(&self) -> bool { self.0 == 0 }

    /// `sigdelset`/`sigclear`: drop a pending signal (e.g. ignored on delivery).
    pub fn clear(&mut self, sig: u32) {
        if sig != 0 && (sig as usize) < NSIG { self.0 &= !(1u64 << sig); }
    }
}

/// `rt_sigaction` disposition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignalAction {
    Default,
    Ignore,
    Handler(u64),
}

/// Per-process signal state: the action table + the pending mask. Host-testable
/// and usable by linuxserver directly.
pub struct SignalTable {
    actions: [SignalAction; NSIG],
    pub pending: SignalSet,
    /// Mask of blocked signals (`sigprocmask`): blocked pending signals are
    /// not taken until unblocked.
    pub blocked: u64,
}

impl SignalTable {
    pub const fn new() -> Self {
        SignalTable { actions: [SignalAction::Default; NSIG], pending: SignalSet(0), blocked: 0 }
    }

    /// `rt_sigaction(sig, action)`.
    pub fn set_action(&mut self, sig: u32, act: SignalAction) -> Result<(), u32> {
        if sig == 0 || sig as usize >= NSIG { return Err(errno::EINVAL); }
        self.actions[sig as usize] = act;
        Ok(())
    }

    pub fn action(&self, sig: u32) -> Option<SignalAction> {
        if sig == 0 || sig as usize >= NSIG { return None; }
        Some(self.actions[sig as usize])
    }

    /// Deliver `sig` to this process: raise it pending unless ignored or
    /// blocked (a blocked signal stays pending for a later `deliver`).
    pub fn deliver(&mut self, sig: u32) -> bool {
        if sig == 0 || sig as usize >= NSIG { return false; }
        match self.actions[sig as usize] {
            SignalAction::Ignore => return false,
            _ => {}
        }
        self.pending.raise(sig)
    }

    /// `sigprocmask(SIG_SETMASK, mask)`.
    pub fn set_mask(&mut self, mask: u64) { self.blocked = mask & !1; }

    /// Take the lowest pending signal that is not blocked.
    pub fn take_deliverable(&mut self) -> Option<u32> {
        let ready = self.pending.0 & !self.blocked;
        if ready == 0 { return None; }
        let sig = ready.trailing_zeros();
        self.pending.clear(sig);
        Some(sig)
    }
}

/// Cross-zone signal authorization: the server asks whether a signal may be
/// sent from zone `from` to zone `to` (same zone always allowed; otherwise the
/// `zoned` cross-zone edge `OP_CHECK_EDGE` must be declared).
pub trait SignalAuth {
    /// True when a cross-zone edge `from -> to` is authorized.
    fn edge_allowed(&mut self, from: u8, to: u8) -> bool;
}

/// Check whether `from` may signal `to` (same zone always allowed, else the
/// `SignalAuth` query). A denied cross-zone signal maps to `EPERM`.
pub fn authorize_signal<A: SignalAuth + ?Sized>(auth: &mut A, from: u8, to: u8) -> Result<(), u32> {
    if from == to { return Ok(()); }
    if auth.edge_allowed(from, to) { Ok(()) } else { Err(errno::EPERM) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_set_semantics() {
        let mut s = SignalSet::new();
        assert!(!s.raise(0));
        assert!(!s.raise(64));
        assert!(s.raise(9));
        assert!(!s.raise(9)); // already pending
        assert!(s.raise(2));
        assert!(s.is_pending(2) && s.is_pending(9));
        assert_eq!(s.take(), Some(2)); // lowest first
        assert_eq!(s.take(), Some(9));
        assert_eq!(s.take(), None);
        assert!(s.is_empty());
    }

    #[test]
    fn signal_table_actions_and_mask() {
        let mut t = SignalTable::new();
        assert_eq!(t.set_action(0, SignalAction::Ignore), Err(errno::EINVAL));
        t.set_action(10, SignalAction::Ignore).unwrap();
        t.set_action(15, SignalAction::Handler(0x1234)).unwrap();
        assert!(!t.deliver(10)); // ignored: not pending
        assert!(t.deliver(15));
        // Blocked: stays pending, not deliverable.
        t.set_mask(1 << 15);
        assert_eq!(t.take_deliverable(), None);
        assert!(t.pending.is_pending(15));
        t.set_mask(0);
        assert_eq!(t.take_deliverable(), Some(15));
        assert!(!t.pending.is_pending(15));
    }

    struct MockAuth { edge: bool }
    impl SignalAuth for MockAuth {
        fn edge_allowed(&mut self, _from: u8, _to: u8) -> bool { self.edge }
    }

    #[test]
    fn cross_zone_signal_requires_declared_edge() {
        let mut auth = MockAuth { edge: false };
        assert_eq!(authorize_signal(&mut auth, 0, 0), Ok(())); // same zone
        assert_eq!(authorize_signal(&mut auth, 0, 1), Err(errno::EPERM));
        auth.edge = true;
        assert_eq!(authorize_signal(&mut auth, 0, 1), Ok(()));
    }
}
