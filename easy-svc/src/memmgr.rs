//! Dynamic memory-manager protocol (`IF_MEMMGR`) shared by the coreland
//! `memmgr` server and its clients (linuxserver, darwulator, andrulator, ...).
//!
//! seL4 only allocates objects from `Untyped_Retype` sources, so a service
//! can never grow past the RAM untypeds its parent carved for it. `memmgr`
//! owns one large RAM untyped pool (declared as a manifest `untyped` on the
//! coreland side) and hands out power-of-two child untyped capabilities on
//! request, splitting and recombining them like a seL4 untyped allocator:
//!
//! * requests are in pages (4 KiB); a request of `1 << bits` pages is served
//!   as a single child untyped of size `bits` (the largest power-of-two
//!   block the pool has free). The pool never hands out less than the
//!   requested power of two.
//! * each child untyped cap is transferred back through the seL4 receive
//!   slot (same mechanism as displayd `OP_GET_FRAME`), so the caller
//!   installs it in its own CSpace and uses it directly with
//!   `Untyped_Retype`.
//! * `OP_FREE` revokes the caller's child untyped (CNode_Revoke on the local
//!   cap returns the block to the kernel and the manager re-merges it), so
//!   memory can be recycled by a long-lived service.
//! * the manager also accounts per-client usage (`OP_STATS`) and enforces a
//!   quota (`OP_SET_QUOTA`), with `OP_SET_QUOTA` only honoured for clients
//!   that hold the admin token (`IF_ZONE_ADMIN`-style cap or the first
//!   client granted the manager's admin interface).
//!
//! Wire protocol (word-based, same envelope as every easy-svc service):
//!   OP_ALLOC (1): word0 = pages (u64, rounded up to a power of two)
//!                 -> reply value = bytes allocated (0 on OOM), cap installed
//!                    at the caller's RECV_SLOT is a RAM untyped cap of that
//!                    size (level of the pool's untyped chain).
//!   OP_FREE  (2): word0 = size_bits of the untyped to return
//!                 -> reply value = 1 on success (caller must first delete
//!                    its local untyped cap / revoke it).
//!   OP_STATS (3): -> reply value = (used_pages << 32) | quota_pages (0 quota
//!                    = unlimited).
//!   OP_SET_QUOTA (4): word0 = quota_pages -> reply 1 (admin only).

use easyrt as e;
use crate::{ipc, session};

pub const OP_ALLOC: u32 = 1;
pub const OP_FREE: u32 = 2;
pub const OP_STATS: u32 = 3;
pub const OP_SET_QUOTA: u32 = 4;

pub const PAGE_BYTES: u64 = 4096;
/// Smallest untyped the manager hands out (4 pages = 16 KiB; seL4's minimum
/// untyped is 16 bytes, but a page-granular pool matches the kernel's 4 KiB
/// frames and keeps the split arithmetic simple).
pub const MIN_ALLOC_PAGES: u64 = 4;

/// Reply encoding for `OP_STATS`.
pub const fn stats_word(used_pages: u64, quota_pages: u64) -> u64 {
    ((used_pages & 0xffff_ffff) << 32) | (quota_pages & 0xffff_ffff)
}
pub const fn stats_used_pages(w: u64) -> u64 { (w >> 32) & 0xffff_ffff }
pub const fn stats_quota_pages(w: u64) -> u64 { w & 0xffff_ffff }

/// Client handle for the `IF_MEMMGR` interface endpoint.
#[derive(Clone, Copy)]
pub struct MemClient {
    pub ep: u64,
}

impl MemClient {
    /// Open a client on the interface endpoint cap slot `ep`.
    pub unsafe fn new(ep: u64) -> MemClient { MemClient { ep } }

    /// Allocate `pages` pages (rounded up to a power of two) of RAM from the
    /// manager. The child untyped capability is installed into this thread's
    /// `ipc::RECV_SLOT`. Returns `(cap_slot, size_bits)`; callers must
    /// release the slot (or keep the untyped in their CSpace, which is the
    /// normal case for a long-lived service) and `OP_FREE` it when done.
    pub unsafe fn alloc_pages(&mut self, pages: u64) -> Option<(u64, u64)> {
        self.alloc_pages_token(pages).map(|(s, b, _)| (s, b))
    }

    /// Same as [`alloc_pages`](Self::alloc_pages) but also returns the lease
    /// token (reply word 1), which `free_token` accepts to free this exact
    /// lease when several same-size leases are held.
    pub unsafe fn alloc_pages_token(&mut self, pages: u64) -> Option<(u64, u64, u64)> {
        let want = pages.max(1);
        let bits = (want - 1).next_power_of_two().trailing_zeros();
        let size_bits = bits as u64 + 12; // pages -> bytes
        let label = OP_ALLOC as u64;
        let info = e::mi_new(label, 0, 0, 1);
        ipc::set_recv_slot(e::SELF_CNODE, ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
        let _ = e::call(self.ep, info, &[want], &[]);
        let m = ipc::collect();
        let r = session::Reply(m.get(0));
        if r.is_err() || r.value() == 0 { return None; }
        if m.ncaps == 0 { return None; }
        Some((m.caps[0], size_bits, m.get(1)))
    }

    /// Return a previously allocated untyped. The caller must delete/revoke
    /// its local capability first so the kernel has no remaining child caps.
    pub unsafe fn free_bits(&mut self, size_bits: u64) -> bool {
        let info = e::mi_new(OP_FREE as u64, 0, 0, 1);
        let _ = e::call(self.ep, info, &[size_bits], &[]);
        let m = ipc::collect();
        let r = session::Reply(m.get(0));
        !r.is_err() && r.value() != 0
    }

    /// Return the specific lease identified by `token` (from
    /// [`alloc_pages_token`](Self::alloc_pages_token)). The size word is sent
    /// for wire compatibility; the token selects the lease.
    pub unsafe fn free_token(&mut self, size_bits: u64, token: u64) -> bool {
        let info = e::mi_new(OP_FREE as u64, 0, 0, 2);
        let _ = e::call(self.ep, info, &[size_bits, token], &[]);
        let m = ipc::collect();
        let r = session::Reply(m.get(0));
        !r.is_err() && r.value() != 0
    }

    /// `(used_pages, quota_pages)` (quota 0 = unlimited).
    pub unsafe fn stats(&mut self) -> (u64, u64) {
        let info = e::mi_new(OP_STATS as u64, 0, 0, 0);
        let _ = e::call(self.ep, info, &[], &[]);
        let m = ipc::collect();
        let r = session::Reply(m.get(0));
        if r.is_err() { return (0, 0); }
        (stats_used_pages(r.value()), stats_quota_pages(r.value()))
    }

    /// Admin-only quota update (0 = unlimited).
    pub unsafe fn set_quota_pages(&mut self, quota_pages: u64) -> bool {
        let info = e::mi_new(OP_SET_QUOTA as u64, 0, 0, 1);
        let _ = e::call(self.ep, info, &[quota_pages], &[]);
        let m = ipc::collect();
        let r = session::Reply(m.get(0));
        !r.is_err() && r.value() != 0
    }
}
