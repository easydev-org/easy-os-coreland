//! ABI-neutral wait primitives.
//!
//! Every lator has its own wait *shape* — Linux `epoll`/`poll`/`select`,
//! FreeBSD/Darwin `kqueue`, illumos event ports, Windows
//! `NtWaitForMultipleObjects`/IOCP — but they all share the same pieces:
//!
//!   * a [`WaitSet`]: a set of object ids plus an optional deadline;
//!   * a [`WaitQueue`]: parked waiters (thread + saved Reply) that are woken
//!     by a token (an object id, a completion key, a timer);
//!   * a [`WaitBackend`] trait: the lator's own event-source loop (epoll,
//!     kqueue, evport, IOCP) which fills a `WaitSet` and decides what is
//!     ready. The generic runtime only provides the set/queue/deadline
//!     bookkeeping and the kernel-timer integration.
//!
//! This keeps `pending_epoll`/`pending_kqueue`/`pending_wait_set` out of the
//! generic layer while still sharing the "park reply → wake with token →
//! arm kernel timer" machinery.

use alloc::vec::Vec;

/// A set of waitable object ids with an optional deadline.
#[derive(Clone, Debug)]
pub struct WaitSet {
    ids: Vec<u64>,
    /// Absolute monotonic deadline in milliseconds; `None` = wait forever.
    pub deadline_ms: Option<u64>,
}

impl WaitSet {
    pub const fn new() -> WaitSet { WaitSet { ids: Vec::new(), deadline_ms: None } }

    /// Add a waitable object id (ignored if already present).
    pub fn insert(&mut self, id: u64) {
        if !self.ids.contains(&id) { self.ids.push(id); }
    }
    /// Remove a waitable object id.
    pub fn remove(&mut self, id: u64) {
        if let Some(p) = self.ids.iter().position(|&x| x == id) { self.ids.remove(p); }
    }
    pub fn contains(&self, id: u64) -> bool { self.ids.contains(&id) }
    pub fn len(&self) -> usize { self.ids.len() }
    pub fn is_empty(&self) -> bool { self.ids.is_empty() }
    pub fn ids(&self) -> &[u64] { &self.ids }
    pub fn clear(&mut self) { self.ids.clear(); self.deadline_ms = None; }

    /// Return the first id for which `ready(id)` is true (level-triggered
    /// poll), or None.
    pub fn first_ready<F: FnMut(u64) -> bool>(&self, mut ready: F) -> Option<u64> {
        self.ids.iter().copied().find(|&id| ready(id))
    }

    /// Milliseconds until the deadline from `now_ms` (None = infinite, 0 =
    /// already expired).
    pub fn timeout_ms(&self, now_ms: u64) -> Option<u64> {
        self.deadline_ms.map(|d| d.saturating_sub(now_ms))
    }
}

impl Default for WaitSet {
    fn default() -> Self { WaitSet::new() }
}

/// A parked waiter: the guest thread/task id and the lator's saved Reply
/// token (a Reply capability slot or an opaque lator token).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiter {
    /// Guest thread/task id (badge of the fault endpoint).
    pub tid: u64,
    /// Lator token to complete the deferred reply (saved Reply cap slot, or
    /// an opaque index into the lator's own table).
    pub token: u64,
    /// Object id / event key the waiter is waiting for (0 = any).
    pub key: u64,
    /// Absolute deadline in milliseconds (u64::MAX = infinite).
    pub deadline_ms: u64,
}

/// A queue of parked waiters with per-waiter keys and deadlines.
#[derive(Clone, Debug, Default)]
pub struct WaitQueue {
    waiters: Vec<Waiter>,
}

impl WaitQueue {
    pub const fn new() -> WaitQueue { WaitQueue { waiters: Vec::new() } }

    /// Park a waiter. A tid that is already parked is replaced.
    pub fn park(&mut self, w: Waiter) {
        if let Some(p) = self.waiters.iter().position(|x| x.tid == w.tid) {
            self.waiters[p] = w;
        } else {
            self.waiters.push(w);
        }
    }

    /// Wake the first waiter whose key matches (0 = any), returning it.
    pub fn wake_key(&mut self, key: u64) -> Option<Waiter> {
        let p = self.waiters.iter().position(|w| w.key == key || w.key == 0)?;
        Some(self.waiters.remove(p))
    }

    /// Wake the first waiter (any key).
    pub fn wake_any(&mut self) -> Option<Waiter> {
        if self.waiters.is_empty() { None } else { Some(self.waiters.remove(0)) }
    }

    /// Wake every waiter (e.g. a broadcast event / process exit).
    pub fn wake_all(&mut self) -> Vec<Waiter> {
        core::mem::take(&mut self.waiters)
    }

    /// Remove the waiter for `tid` (e.g. a signal interrupted the wait);
    /// returns it when present.
    pub fn cancel(&mut self, tid: u64) -> Option<Waiter> {
        let p = self.waiters.iter().position(|w| w.tid == tid)?;
        Some(self.waiters.remove(p))
    }

    /// Collect every waiter whose deadline is <= `now_ms` (timed out).
    pub fn take_expired(&mut self, now_ms: u64) -> Vec<Waiter> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.waiters.len() {
            if self.waiters[i].deadline_ms <= now_ms {
                out.push(self.waiters.remove(i));
            } else { i += 1; }
        }
        out
    }

    /// Earliest finite deadline among parked waiters (None = all infinite).
    pub fn earliest_deadline_ms(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for w in &self.waiters {
            if w.deadline_ms != u64::MAX {
                best = Some(match best { Some(b) => b.min(w.deadline_ms), None => w.deadline_ms });
            }
        }
        best
    }

    /// True when `tid` is parked.
    pub fn contains(&self, tid: u64) -> bool { self.waiters.iter().any(|w| w.tid == tid) }

    /// The waiter for `tid`, if parked.
    pub fn get(&self, tid: u64) -> Option<Waiter> { self.waiters.iter().find(|w| w.tid == tid).copied() }

    pub fn len(&self) -> usize { self.waiters.len() }
    pub fn is_empty(&self) -> bool { self.waiters.is_empty() }
    pub fn waiters(&self) -> &[Waiter] { &self.waiters }
}

/// What a lator's wait backend produced for one wait step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    /// One or more objects are ready (the lator fills the result itself).
    Ready,
    /// The deadline passed with nothing ready.
    TimedOut,
    /// A signal/exit interrupted the wait.
    Interrupted,
}

/// A lator's event-source backend (Linux epoll/poll/select, BSD kqueue,
/// illumos evport, Windows wait-set/IOCP). The lator implements this over its
/// own object table; the generic runtime only arms timers and parks waiters.
pub trait WaitBackend {
    /// Check `set` without blocking. Returns Ready when at least one object is
    /// ready, TimedOut when the deadline already passed, or Ready with nothing
    /// (the caller re-parks).
    fn poll(&mut self, set: &WaitSet, now_ms: u64) -> WaitOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waitset_and_queue() {
        let mut ws = WaitSet::new();
        ws.insert(7);
        ws.insert(9);
        ws.deadline_ms = Some(1000);
        assert_eq!(ws.timeout_ms(400), Some(600));
        assert_eq!(ws.first_ready(|id| id == 9), Some(9));
        assert_eq!(ws.first_ready(|_| false), None);
        let mut q = WaitQueue::new();
        q.park(Waiter { tid: 1, token: 11, key: 7, deadline_ms: 500 });
        q.park(Waiter { tid: 2, token: 22, key: 9, deadline_ms: u64::MAX });
        assert_eq!(q.earliest_deadline_ms(), Some(500));
        assert_eq!(q.wake_key(9).map(|w| w.tid), Some(2));
        assert!(q.take_expired(500).iter().any(|w| w.tid == 1));
        assert!(q.is_empty());
        q.park(Waiter { tid: 3, token: 33, key: 0, deadline_ms: u64::MAX });
        assert_eq!(q.cancel(3).map(|w| w.token), Some(33));
        q.park(Waiter { tid: 4, token: 44, key: 0, deadline_ms: u64::MAX });
        assert_eq!(q.wake_all().len(), 1);
    }
}
