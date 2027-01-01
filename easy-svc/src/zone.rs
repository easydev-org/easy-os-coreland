//! `zonemgr` (zone manager) wire protocol — coreland mechanism layer.
//!
//! A zone is an isolation boundary in ring 3 (capability isolation + its own
//! address space + a supervised subtree). The zone manager is the coreland
//! service that owns **zone bookkeeping** and delegates actual task creation
//! to `init`'s `IF_INIT_CTL` (`OP_SPAWN`/`OP_WAIT`/`OP_KILL`), so there is
//! still exactly one spawner (seL4 root task = `init`).
//!
//! Two endpoints are exposed (see `docs/zone.md`):
//!   * `zone-ctl`       (interface kind [`IF_ZONE_CTL`])  — every service in
//!     the zone: `OP_SPAWN`/`OP_KILL`/`OP_STATUS`.
//!   * `zone-admin-ctl` (interface kind [`IF_ZONE_ADMIN`]) — only services the
//!     zone declares as admin: `OP_SET_QUOTA`/`OP_QUOTA`/`OP_SUBZONE`/
//!     `OP_RECONCILE`/`OP_UPDATE_FRAG`/`OP_ROLLBACK_FRAG`/`OP_GEN`.
//!
//! Privileged ops on the plain endpoint are denied (errno `EACCES`), matching
//! the policy in `docs/zone.md`.
//!
//! Zone manager state (host-testable, in this module):
//!   * a fixed table of zones, each with a dynamic-instance quota and the list
//!     of pids it owns;
//!   * `spawn(zone, name_hash, ...)`: enforce the zone quota, call the
//!     injected `spawn_fn`, record the pid under the zone;
//!   * `kill(zone, pid)`: only pids owned by the zone; call `kill_fn`;
//!   * `status(zone)`: `(live, quota, generation)`.

#![allow(dead_code)]

use crate::errno;

/// Interface kind for the zone control endpoint (every service in the zone).
pub const IF_ZONE_CTL: u16 = 13;
/// Interface kind for the zone admin endpoint (declared admins only).
/// NOTE: `IF_ZONE_ADMIN` in `proto` is 13 as well; the admin endpoint uses a
/// distinct kind so a manifest can grant both. Kept here for clarity.
pub const IF_ZONE_ADMIN_CTL: u16 = 23;

pub const OP_PING: u32 = 1000;
pub const OP_RECONCILE: u32 = 1001;
pub const OP_STATUS: u32 = 1012;
pub const OP_DECLARE: u32 = 1013;
pub const OP_SUBZONE: u32 = 1014;
pub const OP_SET_QUOTA: u32 = 1015;
pub const OP_QUOTA: u32 = 1016;
pub const OP_UPDATE_FRAG: u32 = 1017;
pub const OP_ROLLBACK_FRAG: u32 = 1018;
pub const OP_GEN: u32 = 1019;
pub const OP_SPAWN: u32 = 1010;
pub const OP_KILL: u32 = 1011;
pub const OP_MEM_QUOTA: u32 = 1020;
pub const OP_SET_MEM_QUOTA: u32 = 1021;
/// Bind a PCI requester id's DMA domain to a zone (admin): when the zone is
/// destroyed its bound domains are torn down (platformd OP_DOMAIN_DESTROY).
pub const OP_BIND_DOMAIN: u32 = 1022;
/// Destroy a zone: kill its pids and tear down every DMA domain bound to it
/// (P1.2 IOMMU domain x zone). Admin only.
pub const OP_DESTROY_ZONE: u32 = 1023;
/// Zone policy liveness query (easy-os-zone `zone-policy` driver):
/// word0 = zone, word1 = pid -> reply 1 when the pid is still running (the
/// `init` OP_WAIT result delegated through zoned), 0 otherwise. Admin only.
pub const OP_ZONE_PID_ALIVE: u32 = 1028;
/// Signal a process in another zone (POSIX gap 10.4): word0 = from_zone,
/// word1 = to_zone, word2 = target pid, word3 = signal number -> reply 1 when
/// delivered (authorized by the declared cross-zone edge), 0 when the target
/// does not exist, EPERM when the edge is not declared. Admin only.
pub const OP_ZONE_SIGNAL: u32 = 1029;
/// Take the next pending cross-zone signal queued for `zone` (word0 = zone)
/// -> signal number (0 = none). Admin only.
pub const OP_ZONE_SIGNAL_TAKE: u32 = 1030;
/// Check a cross-zone edge (P1.7 SCM_RIGHTS / cross-zone name resolution):
/// word0 = from_zone, word1 = to_zone -> reply 1 when the edge is declared
/// (or same zone), else ENOSYS/0. Read-only (no admin right needed): a zone
/// may ask whether it is allowed to reach another zone before resolving a
/// `zone::name` or passing a capability (SCM_RIGHTS) to it.
pub const OP_CHECK_EDGE: u32 = 1027;
/// Reconfigure a zone from the shared evaluator's plan (admin): word0 = zone.
/// zoned asks the evaluator (IF_RECONFIG, or the static `ZONE_RECONFIG_PLAN`
/// startup plan when no evaluator is attached) for the desired service set,
/// reconciles the zone's dynamic instances (spawn missing, kill extras) and
/// bumps the zone's manifest generation. Reply = spawned | killed<<16 |
/// generation<<32. Admin only.
pub const OP_RECONFIG: u32 = 1031;
/// P3.1 zone VM backend: create a VM for a zone (word0 = zone, word1 = guest
/// RAM pages) via the optional IF_VMM (vmmd) cap; returns the VM index or
/// u64::MAX when no VMM is attached. Admin only.
pub const OP_ZONE_VM_CREATE: u32 = 1024;
/// Run the zone's VM (word0 = zone, word1 = entry RIP) -> exit reason.
pub const OP_ZONE_VM_RUN: u32 = 1025;
/// Destroy the zone's VM (word0 = zone) -> 0; called on zone exit too.
pub const OP_ZONE_VM_DESTROY: u32 = 1026;

/// Maximum zones and dynamic instances per zone (matches docs/zone.md).
pub const MAX_ZONES: usize = 8;
pub const MAX_DYN: usize = 16;
/// Maximum declared cross-zone edges (POSIX gap 10.5: a zone may reach a
/// name in another zone only when the manifest declares the edge).
pub const MAX_EDGES: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Zone {
    pub used: bool,
    pub quota: u32,       // 0 = unlimited
    pub live: u32,
    pub generation: u32,
    pub pids: [u64; MAX_DYN],
    /// Name hash of the service each pid is an instance of (0 = unknown), so
    /// OP_RECONFIG / reconcile_plan can match the live set against a desired
    /// plan produced by the shared configuration evaluator.
    pub hashes: [u32; MAX_DYN],
    pub npids: u8,
}

const EMPTY_ZONE: Zone = Zone {
    used: false, quota: 0, live: 0, generation: 0, pids: [0; MAX_DYN], hashes: [0; MAX_DYN], npids: 0,
};

/// Zone manager state. Pure logic: the actual spawn/kill is delegated to
/// `init` through the `SpawnOps` trait, so this is host-testable.
pub struct ZoneMgr {
    zones: [Zone; MAX_ZONES],
    /// Declared cross-zone edges: (from_zone, to_zone). A cross-zone name
    /// resolution (`zone::name`) is only permitted when the edge exists.
    edges: [(u8, u8); MAX_EDGES],
    nedges: u8,
    /// DMA domains bound to zones: (zone, pci_requester_id). TORN DOWN when
    /// the zone is destroyed (P1.2).
    domains: [(u8, u16); MAX_EDGES],
    ndomains: u8,
    /// Zone VM backend (P3.1): per-zone VM index (u64::MAX = none) in the
    /// attached vmmd; destroyed on zone exit.
    zone_vms: [u64; MAX_ZONES],
}

/// Delegated task creation (implemented over `IF_INIT_CTL` in `main.rs`,
/// mocked in host tests).
pub trait SpawnOps {
    /// Spawn a manifest service by name hash; returns the dynamic pid.
    fn spawn(&mut self, name_hash: u32) -> Result<u64, u32>;
    /// Kill a dynamic pid.
    fn kill(&mut self, pid: u64) -> Result<(), u32>;
    /// True when the pid is still running.
    fn alive(&mut self, pid: u64) -> bool;
}

impl ZoneMgr {
    pub const fn new() -> ZoneMgr {
        ZoneMgr { zones: [EMPTY_ZONE; MAX_ZONES], edges: [(0, 0); MAX_EDGES], nedges: 0,
                  domains: [(0, 0); MAX_EDGES], ndomains: 0,
                  zone_vms: [u64::MAX; MAX_ZONES] }
    }

    /// Declare a cross-zone edge `from -> to` (manifest-declared; policy).
    pub fn declare_edge(&mut self, from: u8, to: u8) -> Result<(), u32> {
        if from == to || from as usize >= MAX_ZONES || to as usize >= MAX_ZONES { return Err(errno::EINVAL); }
        for i in 0..self.nedges as usize {
            if self.edges[i] == (from, to) { return Ok(()); }
        }
        if self.nedges as usize >= MAX_EDGES { return Err(errno::ENOSPC); }
        self.edges[self.nedges as usize] = (from, to);
        self.nedges += 1;
        Ok(())
    }

    /// Bind a DMA domain (PCI rid) to a zone (manifest-declared; policy).
    pub fn bind_domain(&mut self, zone: u8, rid: u16) -> Result<(), u32> {
        if zone as usize >= MAX_ZONES || rid == 0 { return Err(errno::EINVAL); }
        // Binding a DMA domain makes the zone exist (a zone may have a
        // domain before its first spawn).
        let _ = self.find_or_create(zone as usize);
        for i in 0..self.ndomains as usize {
            if self.domains[i] == (zone, rid) { return Ok(()); }
        }
        if self.ndomains as usize >= MAX_EDGES { return Err(errno::ENOSPC); }
        self.domains[self.ndomains as usize] = (zone, rid);
        self.ndomains += 1;
        Ok(())
    }

    /// Rids of the DMA domains bound to `zone` (to tear down on zone exit).
    pub fn zone_domains(&self, zone: u8) -> [u16; MAX_EDGES] {
        let mut out = [0u16; MAX_EDGES];
        let mut n = 0usize;
        for i in 0..self.ndomains as usize {
            if self.domains[i].0 == zone && n < out.len() {
                out[n] = self.domains[i].1;
                n += 1;
            }
        }
        out
    }

    /// Forget a zone's bound domains after they were torn down.
    pub fn clear_zone_domains(&mut self, zone: u8) {
        for i in 0..self.ndomains as usize {
            if self.domains[i].0 == zone { self.domains[i] = (0, 0); }
        }
    }

    /// Bind a VM index to a zone (P3.1; u64::MAX = none).
    pub fn set_zone_vm(&mut self, zone: usize, vm: u64) -> Result<(), u32> {
        if zone >= MAX_ZONES { return Err(errno::EINVAL); }
        let _ = self.find_or_create(zone);
        self.zone_vms[zone] = vm;
        Ok(())
    }
    /// The VM index bound to `zone` (u64::MAX = none).
    pub fn zone_vm(&self, zone: usize) -> u64 {
        if zone >= MAX_ZONES { u64::MAX } else { self.zone_vms[zone] }
    }

    /// Destroy `zone`: kill every live pid owned by it. Returns the number of
    /// pids killed; the caller tears down the bound DMA domains.
    pub fn destroy_zone(&mut self, zone: usize, ops: &mut dyn SpawnOps) -> Result<u32, u32> {
        if zone >= MAX_ZONES || !self.zones[zone].used { return Err(errno::EINVAL); }
        let mut killed = 0u32;
        let mut pids = [0u64; MAX_DYN];
        {
            let z = &mut self.zones[zone];
            pids[..z.npids as usize].copy_from_slice(&z.pids[..z.npids as usize]);
            z.pids = [0; MAX_DYN];
            z.hashes = [0; MAX_DYN];
            z.npids = 0;
            z.live = 0;
        }
        for i in 0..pids.len() {
            if pids[i] != 0 {
                let _ = ops.kill(pids[i]);
                killed += 1;
            }
        }
        self.zones[zone].used = false;
        self.zone_vms[zone] = u64::MAX;
        Ok(killed)
    }

    /// True while `pid` (owned by `zone`) is still running (delegated to the
    /// `SpawnOps::alive` check). Unknown zone or pid -> false.
    pub fn pid_alive(&self, zone: usize, pid: u64, ops: &mut dyn SpawnOps) -> bool {
        if zone >= MAX_ZONES || !self.zones[zone].used { return false; }
        let z = &self.zones[zone];
        let mut owned = false;
        for i in 0..z.npids as usize { if z.pids[i] == pid { owned = true; break; } }
        if !owned { return false; }
        ops.alive(pid)
    }

    /// True when a cross-zone edge `from -> to` is declared (or same zone).
    pub fn edge_allowed(&self, from: u8, to: u8) -> bool {
        if from == to { return true; }
        for i in 0..self.nedges as usize {
            if self.edges[i] == (from, to) { return true; }
        }
        false
    }

    fn find_or_create(&mut self, zone: usize) -> Option<&mut Zone> {
        if zone >= MAX_ZONES { return None; }
        if !self.zones[zone].used {
            self.zones[zone] = EMPTY_ZONE;
            self.zones[zone].used = true;
        }
        Some(&mut self.zones[zone])
    }

    /// Spawn a service in `zone`; the zone's quota (0 = unlimited) limits the
    /// number of live dynamic instances. Declared services are always allowed
    /// (`quota` only applies to dynamic instances recorded here).
    pub fn spawn(&mut self, zone: usize, name_hash: u32, ops: &mut dyn SpawnOps) -> Result<u64, u32> {
        let z = self.find_or_create(zone).ok_or(errno::EINVAL)?;
        // Reap dead pids first so the quota counts only live instances.
        let mut live = 0u32;
        let mut i = 0usize;
        while (i as u8) < z.npids {
            let pid = z.pids[i];
            if pid != 0 && ops.alive(pid) { live += 1; }
            i += 1;
        }
        if z.quota != 0 && live >= z.quota { return Err(errno::ENOSPC); }
        let pid = ops.spawn(name_hash)?;
        // Append the instance record (compacting dead/zero entries first).
        let mut n = 0usize;
        let mut k = 0usize;
        while k < z.npids as usize {
            if z.pids[k] != 0 {
                z.pids[n] = z.pids[k];
                z.hashes[n] = z.hashes[k];
                n += 1;
            }
            k += 1;
        }
        if n < MAX_DYN {
            z.pids[n] = pid;
            z.hashes[n] = name_hash;
            n += 1;
        }
        z.npids = n as u8;
        z.live = live + 1;
        Ok(pid)
    }

    /// Kill a pid owned by `zone` (a pid from another zone is `EACCES`).
    pub fn kill(&mut self, zone: usize, pid: u64, ops: &mut dyn SpawnOps) -> Result<(), u32> {
        if zone >= MAX_ZONES { return Err(errno::EINVAL); }
        if !self.zones[zone].used { return Err(errno::EACCES); }
        let z = &mut self.zones[zone];
        let mut found = false;
        let mut i = 0usize;
        while (i as u8) < z.npids {
            if z.pids[i] == pid { z.pids[i] = 0; z.hashes[i] = 0; found = true; }
            i += 1;
        }
        if !found { return Err(errno::EACCES); }
        ops.kill(pid)?;
        if z.live > 0 { z.live -= 1; }
        Ok(())
    }

    /// Reconcile the dynamic instances of `zone` to a desired service plan
    /// (name hashes from the shared configuration evaluator, `OP_RECONFIG`):
    /// dead instances are reaped, extra instances (not in the plan, or more
    /// copies than requested) are killed, missing ones are spawned (subject to
    /// the zone quota). Returns `(spawned, killed)`.
    pub fn reconcile_plan(&mut self, zone: usize, desired: &[u32], ops: &mut dyn SpawnOps)
        -> Result<(u32, u32), u32>
    {
        if zone >= MAX_ZONES { return Err(errno::EINVAL); }
        let _ = self.find_or_create(zone).ok_or(errno::EINVAL)?;
        // Reap dead pids first.
        {
            let z = &mut self.zones[zone];
            let mut i = 0usize;
            while i < z.npids as usize {
                let pid = z.pids[i];
                if pid != 0 && !ops.alive(pid) {
                    z.pids[i] = 0;
                    z.hashes[i] = 0;
                }
                i += 1;
            }
            // Compact.
            let mut n = 0usize;
            let mut k = 0usize;
            while k < z.npids as usize {
                if z.pids[k] != 0 { z.pids[n] = z.pids[k]; z.hashes[n] = z.hashes[k]; n += 1; }
                k += 1;
            }
            z.npids = n as u8;
            z.live = n as u32;
        }
        let mut want = [0u32; MAX_DYN];
        let dm = desired.len().min(MAX_DYN);
        want[..dm].copy_from_slice(&desired[..dm]);
        let mut killed = 0u32;
        let mut killed_pids = [0u64; MAX_DYN];
        let mut nkill = 0usize;
        {
            let z = &mut self.zones[zone];
            let mut keep = [false; MAX_DYN];
            // First pass: mark one live instance per desired entry.
            let mut used = [false; MAX_DYN];
            for d in 0..dm {
                for i in 0..z.npids as usize {
                    if !used[i] && !keep[i] && z.pids[i] != 0 && z.hashes[i] == want[d] {
                        used[i] = true;
                        keep[i] = true;
                        break;
                    }
                }
            }
            for i in 0..z.npids as usize {
                if z.pids[i] != 0 && !keep[i] {
                    if nkill < killed_pids.len() { killed_pids[nkill] = z.pids[i]; nkill += 1; }
                }
            }
            for i in 0..nkill {
                let pid = killed_pids[i];
                let _ = ops.kill(pid);
                killed += 1;
                for k in 0..z.npids as usize {
                    if z.pids[k] == pid { z.pids[k] = 0; z.hashes[k] = 0; }
                }
            }
            let mut n = 0usize;
            let mut k = 0usize;
            while k < z.npids as usize {
                if z.pids[k] != 0 { z.pids[n] = z.pids[k]; z.hashes[n] = z.hashes[k]; n += 1; }
                k += 1;
            }
            z.npids = n as u8;
            z.live = n as u32;
        }
        // Spawn one instance per desired entry not already present.
        let mut spawned = 0u32;
        for d in 0..dm {
            let have = {
                let z = &self.zones[zone];
                let mut c = 0u32;
                for i in 0..z.npids as usize {
                    if z.pids[i] != 0 && z.hashes[i] == want[d] { c += 1; }
                }
                c
            };
            let need = {
                let mut c = 0u32;
                for k in 0..dm { if want[k] == want[d] { c += 1; } }
                c
            };
            if have < need {
                self.spawn(zone, want[d], ops)?;
                spawned += 1;
            }
        }
        Ok((spawned, killed))
    }

    /// `(live, quota, generation)` of `zone`.
    pub fn status(&self, zone: usize) -> Result<(u32, u32, u32), u32> {
        if zone >= MAX_ZONES || !self.zones[zone].used { return Err(errno::EINVAL); }
        let z = &self.zones[zone];
        Ok((z.live, z.quota, z.generation))
    }

    pub fn set_quota(&mut self, zone: usize, quota: u32) -> Result<(), u32> {
        let z = self.find_or_create(zone).ok_or(errno::EINVAL)?;
        z.quota = quota;
        Ok(())
    }
    pub fn quota(&self, zone: usize) -> Result<u32, u32> {
        if zone >= MAX_ZONES || !self.zones[zone].used { return Err(errno::EINVAL); }
        Ok(self.zones[zone].quota)
    }
    /// Bump the zone's fragment generation (hot fragment update / rollback).
    pub fn bump_gen(&mut self, zone: usize) -> Result<u32, u32> {
        let z = self.find_or_create(zone).ok_or(errno::EINVAL)?;
        z.generation += 1;
        Ok(z.generation)
    }
    pub fn gen(&self, zone: usize) -> Result<u32, u32> {
        if zone >= MAX_ZONES || !self.zones[zone].used { return Err(errno::EINVAL); }
        Ok(self.zones[zone].generation)
    }
}

/// True when `op` is a privileged admin op (only on `zone-admin-ctl`).
pub fn is_admin_op(op: u32) -> bool {
    matches!(op, OP_RECONCILE | OP_RECONFIG | OP_SUBZONE | OP_SET_QUOTA | OP_QUOTA | OP_UPDATE_FRAG
        | OP_ROLLBACK_FRAG | OP_GEN | OP_SET_MEM_QUOTA | OP_MEM_QUOTA | OP_DECLARE
        | OP_BIND_DOMAIN | OP_DESTROY_ZONE | OP_ZONE_VM_CREATE | OP_ZONE_VM_RUN
        | OP_ZONE_VM_DESTROY | OP_ZONE_PID_ALIVE | OP_ZONE_SIGNAL | OP_ZONE_SIGNAL_TAKE)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockOps { next: u64, alive: [u64; 8], n: usize }
    impl MockOps {
        fn new() -> MockOps { MockOps { next: 100, alive: [0; 8], n: 0 } }
    }
    impl SpawnOps for MockOps {
        fn spawn(&mut self, _h: u32) -> Result<u64, u32> {
            let p = self.next; self.next += 1;
            if self.n < 8 { self.alive[self.n] = p; self.n += 1; }
            Ok(p)
        }
        fn kill(&mut self, pid: u64) -> Result<(), u32> {
            for a in self.alive.iter_mut() { if *a == pid { *a = 0; } }
            Ok(())
        }
        fn alive(&mut self, pid: u64) -> bool { self.alive.iter().any(|&a| a == pid) }
    }

    #[test]
    fn zone_spawn_quota_and_kill() {
        let mut z = ZoneMgr::new();
        let mut ops = MockOps::new();
        z.set_quota(0, 2).unwrap();
        let p1 = z.spawn(0, 1, &mut ops).unwrap();
        let p2 = z.spawn(0, 2, &mut ops).unwrap();
        assert_ne!(p1, p2);
        // Quota 2 reached -> ENOSPC.
        assert_eq!(z.spawn(0, 3, &mut ops), Err(errno::ENOSPC));
        assert_eq!(z.status(0).unwrap().0, 2);
        // Kill one, then spawn succeeds again.
        z.kill(0, p1, &mut ops).unwrap();
        let p3 = z.spawn(0, 4, &mut ops).unwrap();
        assert_ne!(p3, p1);
        // Killing a pid from another zone is EACCES.
        assert_eq!(z.kill(1, p2, &mut ops), Err(errno::EACCES));
        // Unlimited zone (quota 0).
        z.set_quota(1, 0).unwrap();
        for i in 0..5 { z.spawn(1, 10 + i, &mut ops).unwrap(); }
        assert_eq!(z.quota(1).unwrap(), 0);
    }

    #[test]
    fn reconcile_plan_spawns_and_kills() {
        let mut z = ZoneMgr::new();
        let mut ops = MockOps::new();
        z.set_quota(0, 4).unwrap();
        // Desired: two instances of hash 7.
        let (sp, kl) = z.reconcile_plan(0, &[7, 7], &mut ops).unwrap();
        assert_eq!((sp, kl), (2, 0));
        // Same plan again -> no-op (idempotent).
        let (sp, kl) = z.reconcile_plan(0, &[7, 7], &mut ops).unwrap();
        assert_eq!((sp, kl), (0, 0));
        // New plan: one instance of hash 9 -> kill the two 7s, spawn one 9.
        let (sp, kl) = z.reconcile_plan(0, &[9], &mut ops).unwrap();
        assert_eq!((sp, kl), (1, 2));
        assert_eq!(z.status(0).unwrap().0, 1);
        // Empty plan kills everything.
        let (sp, kl) = z.reconcile_plan(0, &[], &mut ops).unwrap();
        assert_eq!((sp, kl), (0, 1));
        assert_eq!(z.status(0).unwrap().0, 0);
        // Out-of-range zone.
        assert_eq!(z.reconcile_plan(MAX_ZONES, &[], &mut ops), Err(errno::EINVAL));
    }

    #[test]
    fn zone_vm_backend_binding() {
        let mut z = ZoneMgr::new();
        assert_eq!(z.zone_vm(0), u64::MAX);
        assert_eq!(z.set_zone_vm(0, 3), Ok(()));
        assert_eq!(z.zone_vm(0), 3);
        assert_eq!(z.set_zone_vm(9, 1), Err(errno::EINVAL));
        let mut ops = MockOps::new();
        let _ = z.spawn(0, 1, &mut ops).unwrap();
        let _ = z.destroy_zone(0, &mut ops);
        assert_eq!(z.zone_vm(0), u64::MAX);
    }

    #[test]
    fn zone_domains_are_bound_and_cleared() {
        let mut z = ZoneMgr::new();
        assert_eq!(z.bind_domain(0, 0x18), Ok(()));
        assert_eq!(z.bind_domain(0, 0x19), Ok(()));
        assert_eq!(z.bind_domain(0, 0x18), Ok(())); // idempotent
        assert_eq!(z.bind_domain(9, 0x18), Err(errno::EINVAL));
        assert_eq!(z.bind_domain(0, 0), Err(errno::EINVAL));
        let d = z.zone_domains(0);
        assert_eq!(d[0], 0x18);
        assert_eq!(d[1], 0x19);
        assert_eq!(d[2], 0);
        let mut ops = MockOps::new();
        let _ = z.spawn(0, 1, &mut ops).unwrap();
        assert_eq!(z.destroy_zone(0, &mut ops), Ok(1));
        z.clear_zone_domains(0);
        assert_eq!(z.zone_domains(0)[0], 0);
    }

    #[test]
    fn cross_zone_edges_are_opt_in() {
        let mut z = ZoneMgr::new();
        // Same zone always allowed.
        assert!(z.edge_allowed(0, 0));
        // Cross-zone edge denied until declared.
        assert!(!z.edge_allowed(0, 1));
        assert_eq!(z.declare_edge(0, 1), Ok(()));
        assert!(z.edge_allowed(0, 1));
        // The reverse edge is separate.
        assert!(!z.edge_allowed(1, 0));
        // Self-edge and out-of-range are rejected.
        assert!(!is_admin_op(OP_CHECK_EDGE));
        assert!(z.edge_allowed(0, 1));
        assert_eq!(z.declare_edge(1, 1), Err(errno::EINVAL));
        assert_eq!(z.declare_edge(0, MAX_ZONES as u8), Err(errno::EINVAL));
    }

    #[test]
    fn zone_generation_and_admin_ops() {
        let mut z = ZoneMgr::new();
        assert_eq!(z.bump_gen(2).unwrap(), 1);
        assert_eq!(z.bump_gen(2).unwrap(), 2);
        assert_eq!(z.gen(2).unwrap(), 2);
        assert_eq!(z.status(2).unwrap().2, 2);
        assert!(is_admin_op(OP_SET_QUOTA));
        assert!(!is_admin_op(OP_SPAWN));
        assert!(!is_admin_op(OP_STATUS));
    }
}
