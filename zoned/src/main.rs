//! zonemgr — coreland zone manager service (mechanism layer).
//!
//! Owns zone bookkeeping (per-zone dynamic-instance quota, fragment
//! generation, pid ownership) and delegates actual task creation to `init`
//! via `IF_INIT_CTL` (`OP_SPAWN`/`OP_WAIT`/`OP_KILL`), so there is still
//! exactly one spawner. Two endpoints are served on one request endpoint:
//! the caller's badge selects the endpoint (`zone-ctl` badge 1, admin
//! `zone-admin-ctl` badge 2); privileged ops on the plain endpoint are
//! denied with EACCES.
//!
//! Startup caps: [0] own ep, [1] own reply, [2] IF_INIT_CTL (init).

#![no_std]
#![no_main]
#![allow(unsafe_code, unused_unsafe)]
mod service;

use easyrt as e;
use easy_svc::platform;
use easy_svc::service::CAP_OWN_EP;
use easy_svc::zone::{self, SpawnOps, ZoneMgr};
use easy_svc::{errno, initctl, ipc, session, startup, Request, Server};

/// Delegated spawn/kill over `init`'s IF_INIT_CTL endpoint.
struct InitOps { ep: u64 }

impl InitOps {
    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = unsafe { ipc::call(self.ep, op as u64, words, &[]) };
        let r = session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }
}

impl SpawnOps for InitOps {
    fn spawn(&mut self, name_hash: u32) -> Result<u64, u32> {
        let caps = [CAP_OWN_EP, easy_svc::service::CAP_OWN_REPLY];
        let w = initctl::spawn_words(initctl::SPAWN_FROM_MANIFEST, 0, name_hash as u64,
                                     100, 100, 100, &caps);
        self.call(initctl::OP_SPAWN, &w)
    }
    fn kill(&mut self, pid: u64) -> Result<(), u32> {
        self.call(initctl::OP_KILL, &[pid]).map(|_| ())
    }
    fn alive(&mut self, pid: u64) -> bool {
        matches!(self.call(initctl::OP_WAIT, &[pid]), Ok(v) if v == 0)
    }
}

/// Platform client for DMA-domain teardown on zone exit (IF_PLATFORM cap,
/// optional: absent on platforms without an IOMMU).
struct PlatOps { ep: u64 }
impl PlatOps {
    fn destroy_domain(&self, rid: u16) -> Result<(), u32> {
        if self.ep == 0 { return Ok(()); } // no IOMMU: nothing to tear down
        let m = unsafe { ipc::call(self.ep, platform::OP_DOMAIN_DESTROY as u64, &[rid as u64], &[]) };
        let r = session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(()) }
    }
}

/// Optional vmmd client (IF_VMM cap, slot 4): zone VM backend (P3.1).
/// Protocol (easyos-vmm / vmmd): PING 1, VM_CREATE 2 (word0 = guest RAM
/// pages -> vm index), VCPU_RUN 3 (word0 = vm, word1 = entry RIP -> exit
/// reason), VM_DESTROY 5 (word0 = vm -> 0).
struct VmmOps { ep: u64 }
impl VmmOps {
    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        if self.ep == 0 { return Err(errno::ENOSYS); }
        let m = unsafe { ipc::call(self.ep, op as u64, words, &[]) };
        let r = session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }
    fn ping(&self) -> bool { self.call(1, &[]) == Ok(0x564d_4d31) }
    fn create(&self, pages: u64) -> Result<u64, u32> {
        match self.call(2, &[pages.max(1)]) {
            Ok(v) if v != u64::MAX => Ok(v),
            Ok(_) => Err(errno::ENOSPC),
            Err(er) => Err(er),
        }
    }
    fn run(&self, vm: u64, rip: u64) -> Result<u64, u32> { self.call(3, &[vm, rip]) }
    fn destroy(&self, vm: u64) -> Result<u64, u32> { self.call(5, &[vm]) }
}

/// A zone record from the `ZONE_PLAN=` startup env (the easy-os-zone
/// `zone-plan --zone-env` line format):
///   `zone=<name>;preset=<p>;quota=<n>;services=<a,b>;dma=<rid,rid>;vm=<pages>`
/// `|` separates zones.
#[derive(Clone, Copy)]
struct PlanZone {
    idx: usize,
    name: [u8; 32],
    name_len: usize,
    quota: u32,
    vm_pages: u32,
    svc_hashes: [u32; 8],
    nsvc: usize,
    dma: [u16; 8],
    ndma: usize,
}

const EMPTY_PZ: PlanZone = PlanZone {
    idx: 0, name: [0; 32], name_len: 0, quota: 0, vm_pages: 0,
    svc_hashes: [0; 8], nsvc: 0, dma: [0; 8], ndma: 0,
};

#[allow(dead_code)]
fn hex_nib(c: u8) -> Option<u8> {
    match c { b'0'..=b'9' => Some(c - b'0'), b'a'..=b'f' => Some(c - b'a' + 10), b'A'..=b'F' => Some(c - b'A' + 10), _ => None }
}
fn dec_u64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in b { if c.is_ascii_digit() { v = v.saturating_mul(10).saturating_add((c - b'0') as u64); } }
    v
}
/// Parse one `ZONE_PLAN=` value into up to 8 zones (line format above).
fn parse_zone_plan(buf: &[u8]) -> ([PlanZone; 8], usize) {
    let mut out = [EMPTY_PZ; 8];
    let mut n = 0usize;
    for rec in buf.split(|&c| c == b'|') {
        if n >= out.len() || rec.is_empty() { break; }
        let mut z = EMPTY_PZ;
        for field in rec.split(|&c| c == b';') {
            if let Some(eq) = field.iter().position(|&c| c == b'=') {
                let (k, v) = (&field[..eq], &field[eq + 1..]);
                match k {
                    b"idx" => z.idx = dec_u64(v) as usize,
                    b"zone" => {
                        let l = v.len().min(z.name.len());
                        z.name[..l].copy_from_slice(&v[..l]);
                        z.name_len = l;
                    }
                    b"quota" => z.quota = dec_u64(v) as u32,
                    b"vm" => z.vm_pages = dec_u64(v) as u32,
                    b"services" => {
                        for s in v.split(|&c| c == b',') {
                            if s.is_empty() || z.nsvc >= z.svc_hashes.len() { continue; }
                            z.svc_hashes[z.nsvc] = easy_svc::name::name_hash(s);
                            z.nsvc += 1;
                        }
                    }
                    b"dma" => {
                        for d in v.split(|&c| c == b',') {
                            if d.is_empty() || z.ndma >= z.dma.len() { continue; }
                            z.dma[z.ndma] = dec_u64(d) as u16;
                            z.ndma += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        if z.name_len != 0 { out[n] = z; n += 1; }
    }
    (out, n)
}

struct ZoneSrv { mgr: ZoneMgr, ops: InitOps, plat: PlatOps, vmm: VmmOps, #[allow(dead_code)] admin: bool,
    /// Guest RAM pages requested per zone (for transparent VM re-creation after
    /// the vmmd backend restarted and lost its VM table).
    vm_pages: [u32; 8],
    /// Optional IF_RECONFIG endpoint (shared configuration evaluator, P0-2).
    reconf_ep: u64,
    /// Static per-zone desired plans (`ZONE_RECONFIG_PLAN` startup env) used
    /// when no evaluator is attached.
    reconf_static: [u8; 256],
    /// Per-zone pending signal set (POSIX gap 10.4: cross-zone signals are
    /// queued here after the edge check; a zone's signal server takes them).
    zone_sig: [easy_svc::signal::SignalSet; 8] }

/// Execute a parsed zone plan on startup (P0): per zone in order,
/// SET_QUOTA (if quota != 0) -> SPAWN per service (name hash) -> BIND_DOMAIN
/// per DMA rid -> ZONE_VM_CREATE (if vm pages > 0). Uses the same `zoned`
/// handlers as the IPC ops; a failure in one step is logged and skipped.
impl ZoneSrv {
    fn apply_plan(&mut self, buf: &[u8]) -> usize {
        let (zones, n) = parse_zone_plan(buf);
        let mut applied = 0usize;
        for zi in 0..n {
            let z = zones[zi];
            // The zone id is the plan's `idx` (0..=7); a record without it
            // falls back to its position in the list.
            let zid = if z.idx < 8 { z.idx } else { zi };
            if z.quota != 0 { let _ = self.mgr.set_quota(zid, z.quota); }
            for si in 0..z.nsvc {
                let _ = self.mgr.spawn(zid, z.svc_hashes[si], &mut self.ops);
            }
            for di in 0..z.ndma {
                let _ = self.mgr.bind_domain(zid as u8, z.dma[di]);
            }
            if z.vm_pages != 0 && self.vmm.ping() {
                if let Ok(vm) = self.vmm.create(z.vm_pages as u64) {
                    let _ = self.mgr.set_zone_vm(zid, vm);
                    self.vm_pages[zid] = z.vm_pages;
                }
            }
            applied += 1;
        }
        applied
    }
}

fn reply(r: Result<u64, u32>) -> session::Action {
    session::Action::Reply(session::reply_result(r))
}

impl Server for ZoneSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        // seL4 endpoint badge: init mints the provider endpoint with badge 1
        // for IF_ZONE_CTL (every zone service) and badge 2 for
        // IF_ZONE_ADMIN_CTL (declared admins only). A plain zone-ctl caller
        // cannot invoke the privileged ops (EACCES).
        let admin = req.badge == 2;
        match req.op {
            zone::OP_PING => reply(Ok(0x5a4f4e45)), // "ZONE"
            zone::OP_SPAWN => {
                // word0 = zone, word1 = name_hash
                let z = req.word(0) as usize;
                let nh = req.word(1) as u32;
                reply(self.mgr.spawn(z, nh, &mut self.ops))
            }
            zone::OP_KILL => {
                // word0 = zone, word1 = pid
                let z = req.word(0) as usize;
                let pid = req.word(1);
                reply(self.mgr.kill(z, pid, &mut self.ops).map(|_| 0))
            }
            zone::OP_ZONE_SIGNAL => {
                // Cross-zone signal (POSIX gap 10.4): word0 = from_zone,
                // word1 = to_zone, word2 = pid, word3 = sig. A same-zone signal
                // is always allowed; a cross-zone signal requires the declared
                // edge (OP_DECLARE / OP_CHECK_EDGE). The signal is queued in
                // the zoned signal table for the target zone's process.
                if !admin { return reply(Err(errno::EACCES)); }
                let from = req.word(0) as u8;
                let to = req.word(1) as u8;
                let sig = req.word(3) as u32;
                if from as usize >= easy_svc::zone::MAX_ZONES || to as usize >= easy_svc::zone::MAX_ZONES {
                    return reply(Err(errno::EINVAL));
                }
                if !self.mgr.edge_allowed(from, to) { return reply(Err(errno::EPERM)); }
                let ok = easy_svc::signal::SignalSet::new().raise(sig);
                let _ = ok;
                // Queue the signal on the target zone's pending set (the
                // per-zone queue is exposed via OP_ZONE_SIGNAL_TAKE below).
                let z = &mut self.zone_sig[to as usize];
                let raised = z.raise(sig);
                reply(Ok(if raised || z.is_pending(sig) { 1 } else { 0 }))
            }
            zone::OP_ZONE_SIGNAL_TAKE => {
                if !admin { return reply(Err(errno::EACCES)); }
                let z = req.word(0) as usize;
                if z >= easy_svc::zone::MAX_ZONES { return reply(Err(errno::EINVAL)); }
                let s = self.zone_sig[z].take().unwrap_or(0);
                reply(Ok(s as u64))
            }
            zone::OP_ZONE_PID_ALIVE => {
                // zone-policy driver liveness: word0 = zone, word1 = pid.
                if !admin { return reply(Err(errno::EACCES)); }
                let z = req.word(0) as usize;
                let pid = req.word(1);
                reply(Ok(self.mgr.pid_alive(z, pid, &mut self.ops) as u64))
            }
            zone::OP_RECONFIG => {
                if !admin { return reply(Err(errno::EACCES)); }
                // The shared evaluator may publish its IF_RECONFIG endpoint
                // after zoned was spawned: init OP_PUBLISH_IF backfills the
                // declared requirement's CSpace slot (16 + index = 16+5 = 21).
                // The startup page is a spawn-time snapshot (null cap), so
                // probe the live CSpace slot instead.
                if self.reconf_ep == 0 {
                    let s = 16u64 + 5u64;
                    if unsafe { e::debug_cap_identify(s) } == 4 /* endpoint cap */ { self.reconf_ep = s; }
                }
                let z = req.word(0) as usize;
                if z >= easy_svc::zone::MAX_ZONES { return reply(Err(errno::EINVAL)); }
                // Desired service set for this zone: from the shared evaluator
                // (IF_RECONFIG) when attached, else the static
                // ZONE_RECONFIG_PLAN startup plan.
                let mut want = [0u32; easy_svc::reconfig::MAX_PLAN];
                let mut nwant = 0usize;
                if self.reconf_ep != 0 {
                    let c = unsafe { ipc::call(self.reconf_ep, easy_svc::reconfig::OP_PLAN_COUNT as u64, &[z as u64], &[]) };
                    let cr = session::Reply(c.get(0));
                    if cr.is_err() { return reply(Err(cr.errno())); }
                    let cnt = (cr.value() as usize).min(want.len());
                    for i in 0..cnt {
                        let im = unsafe { ipc::call(self.reconf_ep, easy_svc::reconfig::OP_PLAN_ITEM as u64,
                                                     &[z as u64, i as u64], &[]) };
                        let ir = session::Reply(im.get(0));
                        if ir.is_err() { return reply(Err(ir.errno())); }
                        want[nwant] = ir.value() as u32;
                        nwant += 1;
                    }
                    // The shared evaluator has not published a plan for this
                    // zone (yet): fall back to the static ZONE_RECONFIG_PLAN.
                    if nwant == 0 && self.reconf_static[0] != 0 {
                        nwant = easy_svc::reconfig::parse_static_plan(&self.reconf_static[..], z as u8, &mut want);
                    }
                } else if self.reconf_static[0] != 0 {
                    nwant = easy_svc::reconfig::parse_static_plan(&self.reconf_static[..], z as u8, &mut want);
                }
                let (spawned, killed) = match self.mgr.reconcile_plan(z, &want[..nwant], &mut self.ops) {
                    Ok(v) => v,
                    Err(er) => return reply(Err(er)),
                };
                let gen = self.mgr.bump_gen(z).unwrap_or(0);
                reply(Ok((spawned as u64) | ((killed as u64) << 16) | ((gen as u64) << 32)))
            }
            zone::OP_STATUS => match self.mgr.status(req.word(0) as usize) {
                Ok((live, quota, gen)) => reply(Ok((live as u64) | ((quota as u64) << 16) | ((gen as u64) << 48))),
                Err(er) => reply(Err(er)),
            },
            zone::OP_SET_QUOTA => {
                if !admin { return reply(Err(errno::EACCES)); }
                // word0 = zone, word1 = quota
                let z = req.word(0) as usize;
                let q = req.word(1) as u32;
                reply(self.mgr.set_quota(z, q).map(|_| 0))
            }
            zone::OP_QUOTA => {
                if !admin { return reply(Err(errno::EACCES)); }
                reply(self.mgr.quota(req.word(0) as usize).map(|q| q as u64))
            }
            zone::OP_GEN => {
                if !admin { return reply(Err(errno::EACCES)); }
                reply(self.mgr.gen(req.word(0) as usize).map(|g| g as u64))
            }
            zone::OP_BIND_DOMAIN => {
                // word0 = zone, word1 = pci requester id (DMA domain bound to
                // the zone; torn down on zone exit).
                if !admin { return reply(Err(errno::EACCES)); }
                let zone = req.word(0) as u8;
                let rid = req.word(1) as u16;
                reply(self.mgr.bind_domain(zone, rid).map(|_| 1))
            }
            zone::OP_DESTROY_ZONE => {
                // word0 = zone: kill its pids, then tear down every DMA domain
                // bound to it (platformd OP_DOMAIN_DESTROY -> the final
                // IOSpace cap deletion clears the device's context entry and
                // invalidates the IOTLB).
                if !admin { return reply(Err(errno::EACCES)); }
                let zone = req.word(0) as u8;
                let killed = match self.mgr.destroy_zone(zone as usize, &mut self.ops) {
                    Ok(k) => k,
                    Err(er) => return reply(Err(er)),
                };
                // P3.1: the zone's VM (if any) is destroyed with the zone.
                let vm = self.mgr.zone_vm(zone as usize);
                if vm != u64::MAX {
                    let _ = self.vmm.destroy(vm);
                    let _ = self.mgr.set_zone_vm(zone as usize, u64::MAX);
                }
                let rids = self.mgr.zone_domains(zone);
                let mut torn = 0u64;
                for i in 0..rids.len() {
                    if rids[i] != 0 {
                        let _ = self.plat.destroy_domain(rids[i]);
                        torn += 1;
                    }
                }
                self.mgr.clear_zone_domains(zone);
                reply(Ok((killed as u64) | (torn << 32)))
            }
            zone::OP_ZONE_VM_CREATE => {
                // word0 = zone, word1 = guest RAM pages -> vm index.
                if !admin { return reply(Err(errno::EACCES)); }
                let zone = req.word(0) as usize;
                if zone >= easy_svc::zone::MAX_ZONES { return reply(Err(errno::EINVAL)); }
                if !self.vmm.ping() { return reply(Err(errno::ENOSYS)); }
                let pages = req.word(1).max(1) as u32;
                match self.vmm.create(pages as u64) {
                    Ok(vm) => match self.mgr.set_zone_vm(zone, vm) {
                        Ok(()) => { self.vm_pages[zone] = pages; reply(Ok(vm)) },
                        Err(er) => reply(Err(er)),
                    },
                    Err(er) => reply(Err(er)),
                }
            }
            zone::OP_ZONE_VM_RUN => {
                // word0 = zone, word1 = entry RIP -> exit reason (0 = no VM).
                // No vmmd attached (optional IF_VMM absent, issue #27): the VM
                // backend is ENOSYS, not ENOENT.
                if self.vmm.ep == 0 { return reply(Err(errno::ENOSYS)); }
                let zone = req.word(0) as usize;
                let vm = self.mgr.zone_vm(zone);
                if vm == u64::MAX { return reply(Err(errno::ENOENT)); }
                let rip = req.word(1);
                // vmmd exit reasons are 16-bit (cpuid=10, hlt=12, ...); a
                // return above that (u64::MAX / REPLY_VALUE_MASK) is the
                // "stale VM index" sentinel after a vmmd restart.
                match self.vmm.run(vm, rip) {
                    Ok(v) if v <= 0xffffu64 => reply(Ok(v)),
                    // vmmd returns u64::MAX for a missing/stale VM (e.g. after
                    // vmmd itself was restarted by OP_APPLY_MANIFEST, its VM
                    // table is empty): transparently re-create the zone's VM
                    // with the remembered RAM size and run again.
                    Ok(_) | Err(_) if self.vm_pages[zone] != 0 && self.vmm.ping() => {
                        match self.vmm.create(self.vm_pages[zone] as u64) {
                            Ok(new_vm) => {
                                let _ = self.mgr.set_zone_vm(zone, new_vm);
                                reply(self.vmm.run(new_vm, rip))
                            }
                            Err(er) => reply(Err(er)),
                        }
                    }
                    Ok(v) => reply(Ok(v)),
                    Err(er) => reply(Err(er)),
                }
            }
            zone::OP_ZONE_VM_DESTROY => {
                // word0 = zone: destroy its VM and clear the binding.
                if !admin { return reply(Err(errno::EACCES)); }
                if self.vmm.ep == 0 { return reply(Err(errno::ENOSYS)); }
                let zone = req.word(0) as usize;
                let vm = self.mgr.zone_vm(zone);
                if vm == u64::MAX { return reply(Err(errno::ENOENT)); }
                let r = self.vmm.destroy(vm);
                let _ = self.mgr.set_zone_vm(zone, u64::MAX);
                reply(r)
            }
            zone::OP_DECLARE => {
                // word0 = from_zone, word1 = to_zone (cross-zone edge).
                if !admin { return reply(Err(errno::EACCES)); }
                let from = req.word(0) as u8;
                let to = req.word(1) as u8;
                reply(self.mgr.declare_edge(from, to).map(|_| 1))
            }
            zone::OP_CHECK_EDGE => {
                // P1.7: cross-zone authorization for `zone::name` resolution /
                // SCM_RIGHTS capability passing. Read-only: any zone service
                // may ask whether `from -> to` is a declared edge (or the
                // same zone). Reply 1 = allowed, 0 = denied.
                let from = req.word(0) as u8;
                let to = req.word(1) as u8;
                if from as usize >= easy_svc::zone::MAX_ZONES || to as usize >= easy_svc::zone::MAX_ZONES {
                    return reply(Err(errno::EINVAL));
                }
                reply(Ok(if self.mgr.edge_allowed(from, to) { 1 } else { 0 }))
            }
            zone::OP_UPDATE_FRAG => {
                if !admin { return reply(Err(errno::EACCES)); }
                reply(self.mgr.bump_gen(req.word(0) as usize).map(|g| g as u64))
            }
            zone::OP_ROLLBACK_FRAG => {
                if !admin { return reply(Err(errno::EACCES)); }
                reply(self.mgr.gen(req.word(0) as usize).map(|g| g as u64))
            }
            _ => reply(Err(errno::ENOSYS)),
        }
    }
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply_cap = startup::cap_slot(1).unwrap_or(0);
        let ctl_ep = startup::cap_slot(2).unwrap_or(0);
        // Optional IF_PLATFORM cap (slot 3): DMA-domain teardown on zone exit.
        let plat_ep = startup::cap_slot(3).unwrap_or(0);
        // Optional IF_VMM cap (slot 4): vmmd zone VM backend (P3.1).
        let vmm_ep = startup::cap_slot(4).unwrap_or(0);
        // Optional IF_RECONFIG cap (slot 5): shared configuration evaluator.
        let reconf_ep = startup::cap_slot(5).unwrap_or(0);
        if ep == 0 || reply_cap == 0 || ctl_ep == 0 {
            e::console_write(b"[zoned] missing caps\n");
            e::exit(1);
        }
        let mut srv = ZoneSrv { mgr: ZoneMgr::new(), ops: InitOps { ep: ctl_ep },
                                plat: PlatOps { ep: plat_ep }, vmm: VmmOps { ep: vmm_ep },
                                reconf_ep, reconf_static: [0u8; 256],
                                vm_pages: [0; 8],
                                admin: false,
                                zone_sig: [easy_svc::signal::SignalSet::new(); 8] };
        // P0: execute the zone plan from the ZONE_PLAN startup env (generated
        // by easy-os-zone `zone-plan --zone-env`), if present.
        let mut pbuf = [0u8; 512];
        let mut plen = 0usize;
        for i in 0..32 {
            let mut b = [0u8; 512];
            let n = startup::env(i, &mut b);
            if n == 0 { break; }
            if let Some(rest) = b[..n].strip_prefix(b"ZONE_PLAN=") {
                let l = rest.len().min(pbuf.len());
                pbuf[..l].copy_from_slice(&rest[..l]);
                plen = l;
                break;
            }
        }
        {
            let mut rb = [0u8; 256];
            let mut rl = 0usize;
            for i in 0..32 {
                let mut b = [0u8; 512];
                let n = startup::env(i, &mut b);
                if n == 0 { break; }
                if let Some(rest) = b[..n].strip_prefix(b"ZONE_RECONFIG_PLAN=") {
                    let l = rest.len().min(rb.len());
                    rb[..l].copy_from_slice(&rest[..l]);
                    rl = l;
                    break;
                }
            }
            if rl > 0 { srv.reconf_static[..rl].copy_from_slice(&rb[..rl]); }
        }
        if plen > 0 {
            let n = srv.apply_plan(&pbuf[..plen]);
            e::console_write(b"[zoned] applied zone plan: ");
            let mut d = [0u8; 8]; let mut m = 0usize; let mut v = n as u64;
            if v == 0 { d[0] = b'0'; m = 1; }
            while v > 0 { d[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
            while m > 0 { m -= 1; e::console_put(d[m]); }
            e::console_write(b" zone(s)\n");
        }
        session::serve(ep, reply_cap, srv);
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zoned] panic\n");
    e::exit(127)
}
