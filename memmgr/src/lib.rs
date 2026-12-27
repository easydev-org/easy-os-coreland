//! memmgr — dynamic RAM untyped manager for a zone (seL4 mechanism only).
//!
//! seL4 only allocates objects from `Untyped_Retype` sources, so a service
//! can never grow past the RAM untypeds its parent carved for it at spawn
//! time. `memmgr` is the coreland memory broker: it owns a large RAM untyped
//! pool (granted at startup as a manifest `untyped` requirement), splits the
//! pool into fixed-size *arena* untypeds, and carves power-of-two child
//! untyped capabilities out of an arena on request. Each child cap is handed
//! to the caller through the standard seL4 receive-slot capability transfer.
//! Clients (linuxserver, darwulator, andrulator, ...) use the child untyped
//! directly with `Untyped_Retype` for Frames / TCBs / page tables.
//!
//! Recycling follows the seL4 untyped model: an arena's `Untyped_Retype`
//! free index is monotonic while it has live child caps, and is reset by the
//! kernel when the last child is deleted. The manager therefore tracks one
//! lease per carved child cap (deleting its own reference on `OP_FREE`) and
//! marks an arena reusable once all its leases have been returned; the next
//! allocation from that arena starts again at offset 0.
//!
//! Per-client accounting: each allocation is charged to the caller's badge
//! (or a unique client id for unbadged callers) and checked against a quota.
//! `OP_SET_QUOTA` (0 = unlimited) is restricted to the first client that
//! called the manager (the admin); `OP_STATS` reports `(used, quota)` pages.

#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easyrt as e;
use easy_svc::{memmgr as proto, session, startup, Request, Server};

pub const OP_ALLOC: u32 = proto::OP_ALLOC;
pub const OP_FREE: u32 = proto::OP_FREE;
pub const OP_STATS: u32 = proto::OP_STATS;
pub const OP_SET_QUOTA: u32 = proto::OP_SET_QUOTA;

/// One child untyped lease.
pub const MAX_LEASES: usize = 128;
/// Fixed arena size: the pool is split into `2^(pool_bits - ARENA_BITS)`
/// arena untypeds so each arena can be reset and reused independently.
pub const ARENA_BITS: u8 = 24; // 16 MiB
pub const MAX_ARENAS: usize = 64;
pub const MAX_CLIENTS: usize = 32;

#[derive(Clone, Copy)]
struct Lease {
    used: bool,
    size_bits: u8,
    arena: u8,
    owner: u32,
    /// Manager's own capability slot for the child untyped (deleted on free).
    cap_slot: u64,
}

const EMPTY_LEASE: Lease = Lease { used: false, size_bits: 0, arena: 0, owner: 0, cap_slot: 0 };

#[derive(Clone, Copy)]
struct Arena {
    cap: u64,
    bits: u8,
    /// Bytes consumed so far in this arena's untyped (0 when all leases are
    /// free and the next retype will reset the kernel free index).
    next_bytes: u64,
    active: u32,
}

const EMPTY_ARENA: Arena = Arena { cap: 0, bits: 0, next_bytes: 0, active: 0 };

#[derive(Clone, Copy)]
struct Client {
    id: u32,
    used_pages: u64,
    quota_pages: u64,
}

const EMPTY_CLIENT: Client = Client { id: 0, used_pages: 0, quota_pages: 0 };

pub struct MemMgrSrv {
    arenas: [Arena; MAX_ARENAS],
    n_arenas: usize,
    leases: [Lease; MAX_LEASES],
    clients: [Client; MAX_CLIENTS],
    next_client: u32,
    /// Client id used for callers whose endpoint cap is unbadged (0).
    unbadged_id: u32,
    admin: u32,
    /// Total allocated bytes across all client accounts (for OP_STATS).
    used_pages: u64,
}

impl MemMgrSrv {
    /// Create a manager over `pool_cap` (an untyped of `pool_bits` bytes).
    /// Splits the pool into equally-sized arena untypeds (at most
    /// `MAX_ARENAS`); when the pool is at most `ARENA_BITS` the pool cap
    /// itself is the single arena.
    pub unsafe fn new(pool_cap: u64, pool_bits: u8) -> Self {
        let mut s = MemMgrSrv {
            arenas: [EMPTY_ARENA; MAX_ARENAS],
            n_arenas: 0,
            leases: [EMPTY_LEASE; MAX_LEASES],
            clients: [EMPTY_CLIENT; MAX_CLIENTS],
            next_client: 1,
            unbadged_id: 0,
            admin: 0,
            used_pages: 0,
        };
        if pool_bits == 0 || pool_cap == 0 { return s; }
        let mut abits = ARENA_BITS.min(pool_bits);
        let mut count = 1usize << (pool_bits - abits);
        while count > MAX_ARENAS {
            abits += 1;
            count >>= 1;
        }
        // Try to split the pool into child untypeds; if splitting fails
        // (e.g. pool smaller than requested), fall back to fewer/larger arenas.
        if abits == pool_bits {
            s.arenas[0] = Arena { cap: pool_cap, bits: abits, next_bytes: 0, active: 0 };
            s.n_arenas = 1;
            return s;
        }
        let mut made = 0usize;
        for _ in 0..count {
            let slot = easy_svc::caps::alloc_slot();
            if unsafe { e::untyped_retype(pool_cap, e::OT_UNTYPED, abits as u64,
                                 e::SELF_CNODE, 0, 0, slot, 1).is_err() } { break; }
            s.arenas[made] = Arena { cap: slot, bits: abits, next_bytes: 0, active: 0 };
            made += 1;
        }
        if made == 0 {
            // Fall back to using the whole pool as one arena.
            s.arenas[0] = Arena { cap: pool_cap, bits: pool_bits, next_bytes: 0, active: 0 };
            s.n_arenas = 1;
        } else {
            s.n_arenas = made;
        }
        s
    }

    /// Resolve (and lazily create) the client id for a caller badge.
    /// Unbadged callers (badge 0) share one client id created on first use.
    fn resolve_client(&mut self, badge: u64) -> Option<u32> {
        let want = badge as u32;
        if want != 0 {
            if self.clients.iter().any(|c| c.id == want) { return Some(want); }
            let free = self.clients.iter_mut().find(|c| c.id == 0)?;
            *free = Client { id: want, used_pages: 0, quota_pages: 0 };
            return Some(want);
        }
        if self.unbadged_id != 0 { return Some(self.unbadged_id); }
        let id = self.next_client;
        self.next_client = self.next_client.wrapping_add(1).max(1);
        let free = self.clients.iter_mut().find(|c| c.id == 0)?;
        *free = Client { id, used_pages: 0, quota_pages: 0 };
        self.unbadged_id = id;
        Some(id)
    }

    fn quota_check(&mut self, badge: u64, pages: u64) -> bool {
        let id = match self.resolve_client(badge) { Some(v) => v, None => return false };
        self.clients.iter().find(|c| c.id == id)
            .map(|c| c.quota_pages == 0 || c.used_pages + pages <= c.quota_pages)
            .unwrap_or(false)
    }

    fn charge(&mut self, badge: u64, pages: u64) {
        let id = self.resolve_client(badge).unwrap_or(0);
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) { c.used_pages += pages; }
        self.used_pages += pages;
    }

    fn uncharge(&mut self, badge: u64, pages: u64) {
        let id = if badge == 0 { self.unbadged_id } else { badge as u32 };
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) {
            c.used_pages = c.used_pages.saturating_sub(pages);
        }
        self.used_pages = self.used_pages.saturating_sub(pages);
    }

    fn owner_id(&mut self, badge: u64) -> u32 {
        self.resolve_client(badge).unwrap_or(if badge == 0 { 0 } else { badge as u32 })
    }

    /// Allocate `req_bits`-sized child untyped; returns the manager's cap
    /// slot for the child untyped (to be copied to the client) and its size
    /// bits.
    fn alloc_bits(&mut self, req_bits: u8, owner: u32) -> Option<(u64, u8)> {
        if req_bits < e::MIN_UNTYPED_BITS as u8 { return None; }
        let obj_bytes = 1u64 << req_bits;
        let lease_idx = self.leases.iter().position(|l| !l.used)?;
        for ai in 0..self.n_arenas {
            let a = self.arenas[ai];
            let arena_bytes = 1u64 << a.bits;
            if req_bits > a.bits { continue; }
            if a.active == 0 {
                // Arena is empty: the kernel resets the untyped's free index
                // on the next retype (no remaining child caps), so start at 0.
                self.arenas[ai].next_bytes = 0;
            }
            let cur = (self.arenas[ai].next_bytes + obj_bytes - 1) & !(obj_bytes - 1);
            if cur + obj_bytes > arena_bytes { continue; }
            let slot = easy_svc::caps::alloc_slot();
            if unsafe { e::untyped_retype(a.cap, e::OT_UNTYPED, req_bits as u64,
                                 e::SELF_CNODE, 0, 0, slot, 1).is_err() } {
                unsafe { let _ = e::cnode_delete(slot, e::ROOT_DEPTH as u64); }
                continue;
            }
            self.arenas[ai].next_bytes = cur + obj_bytes;
            self.arenas[ai].active += 1;
            self.leases[lease_idx] = Lease {
                used: true, size_bits: req_bits, arena: ai as u8, owner, cap_slot: slot,
            };
            return Some((slot, req_bits));
        }
        None
    }

    fn free_bits(&mut self, owner: u32, size_bits: u8) -> bool {
        for i in 0..self.leases.len() {
            let l = self.leases[i];
            if !l.used || l.size_bits != size_bits { continue; }
            if l.owner != owner && owner != 0 && l.owner != 0 { continue; }
            unsafe { let _ = e::cnode_delete(l.cap_slot, e::ROOT_DEPTH as u64); }
            let ai = l.arena as usize;
            self.leases[i] = EMPTY_LEASE;
            if ai < self.n_arenas {
                self.arenas[ai].active = self.arenas[ai].active.saturating_sub(1);
                if self.arenas[ai].active == 0 { self.arenas[ai].next_bytes = 0; }
            }
            return true;
        }
        false
    }

    pub fn stats(&self, badge: u64) -> (u64, u64) {
        let id = if badge == 0 { self.unbadged_id } else { badge as u32 };
        if id == 0 { return (0, 0); }
        match self.clients.iter().find(|c| c.id == id) {
            Some(c) => (c.used_pages, c.quota_pages),
            None => (0, 0),
        }
    }

    pub fn set_quota(&mut self, badge: u64, pages: u64) -> bool {
        let id = match self.resolve_client(badge) { Some(v) => v, None => return false };
        if self.admin == 0 { self.admin = id; }
        if id != self.admin { return false; }
        if let Some(c) = self.clients.iter_mut().find(|c| c.id == id) { c.quota_pages = pages; true }
        else { false }
    }
}

impl Server for MemMgrSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let badge = req.badge;
        let r: Result<u64, u32> = match req.op {
            OP_ALLOC => {
                let want_pages = req.word(0).max(1);
                let bits = 12 + (want_pages - 1).next_power_of_two().trailing_zeros() as u64;
                if bits > 40 || bits < e::MIN_UNTYPED_BITS as u64 {
                    Err(easy_svc::errno::EINVAL)
                } else {
                    let pages = 1u64 << (bits - 12);
                    if !self.quota_check(badge, pages) {
                        Err(easy_svc::errno::ENOSPC)
                    } else {
                        let owner = self.owner_id(badge);
                        match self.alloc_bits(bits as u8, owner) {
                            Some((cap_slot, sz_bits)) => {
                                self.charge(badge, pages);
                                let mut caps = [0u64; e::MSG_MAX_EXTRA_CAPS];
                                caps[0] = cap_slot;
                                return session::Action::ReplyCaps(
                                    session::Reply::ok(1u64 << sz_bits), caps, 1);
                            }
                            None => Err(easy_svc::errno::ENOSPC),
                        }
                    }
                }
            }
            OP_FREE => {
                let bits = req.word(0) as u8;
                if bits < e::MIN_UNTYPED_BITS as u8 {
                    Err(easy_svc::errno::EINVAL)
                } else {
                    let owner = self.owner_id(badge);
                    if self.free_bits(owner, bits) {
                        let pages = 1u64 << (bits as u32).saturating_sub(12);
                        self.uncharge(badge, pages);
                        Ok(1)
                    } else {
                        Err(easy_svc::errno::ENOENT)
                    }
                }
            }
            OP_STATS => {
                let (u, q) = self.stats(badge);
                Ok(proto::stats_word(u, q))
            }
            OP_SET_QUOTA => {
                let q = req.word(0);
                if self.set_quota(badge, q) { Ok(1) } else { Err(easy_svc::errno::EACCES) }
            }
            _ => Err(easy_svc::errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

/// Pool size bits from the `MEMMGR_POOL_BITS=<n>` startup env, defaulting to
/// the declared manifest untyped size.
pub fn pool_bits_from_env(default: u8) -> u8 {
    for i in 0..8 {
        let mut buf = [0u8; 48];
        let n = startup::env(i, &mut buf);
        if n == 0 { break; }
        if let Some(rest) = buf[..n].strip_prefix(b"MEMMGR_POOL_BITS=") {
            let mut v: u32 = 0;
            let mut any = false;
            for &c in rest { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as u32; any = true; } }
            if any && v >= 14 && v <= 32 { return v as u8; }
        }
    }
    default
}

pub fn run() -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    let pool = startup::cap_slot(2).unwrap_or(0);
    if ep == 0 || rep == 0 || pool == 0 {
        e::console_write(b"[memmgr] missing caps\n");
        e::exit(1);
    }
    let bits = pool_bits_from_env(24);
    e::console_write(b"[memmgr] pool_bits=");
    let mut b = [0u8; 3];
    let mut n = 0usize;
    if bits >= 10 { b[n] = b'0' + bits / 10; n += 1; }
    b[n] = b'0' + bits % 10; n += 1;
    e::console_write(&b[..n]);
    e::console_write(b"\n");
    let srv = unsafe { MemMgrSrv::new(pool, bits) };
    e::console_write(b"[memmgr] arenas=");
    let mut ab = [0u8; 3];
    let mut an = 0usize;
    if srv.n_arenas >= 10 { ab[an] = b'0' + (srv.n_arenas / 10) as u8; an += 1; }
    ab[an] = b'0' + (srv.n_arenas % 10) as u8; an += 1;
    e::console_write(&ab[..an]);
    e::console_write(b"\n");
    session::serve(ep, rep, srv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics_word_roundtrip() {
        let w = proto::stats_word(17, 100);
        assert_eq!(proto::stats_used_pages(w), 17);
        assert_eq!(proto::stats_quota_pages(w), 100);
    }

    #[test]
    fn quota_and_accounting() {
        let mut s = MemMgrSrv {
            arenas: [EMPTY_ARENA; MAX_ARENAS],
            n_arenas: 0,
            leases: [EMPTY_LEASE; MAX_LEASES],
            clients: [EMPTY_CLIENT; MAX_CLIENTS],
            next_client: 1,
            unbadged_id: 0,
            admin: 0,
            used_pages: 0,
        };
        assert!(s.quota_check(7, 10));
        s.charge(7, 10);
        assert_eq!(s.used_pages, 10);
        assert!(s.set_quota(7, 12));
        assert!(!s.quota_check(7, 3));
        assert!(s.quota_check(7, 2));
        s.charge(7, 2);
        s.uncharge(7, 12);
        assert_eq!(s.used_pages, 0);
        // second client is not admin -> quota update refused
        assert!(!s.set_quota(9, 5));
        let (u, q) = s.stats(7);
        assert_eq!((u, q), (0, 12));
    }
}
