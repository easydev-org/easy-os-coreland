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
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::platform;
use easy_svc::service::CAP_OWN_EP;
use easy_svc::zone::{self, SpawnOps, ZoneMgr, IF_ZONE_ADMIN_CTL, IF_ZONE_CTL};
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

struct ZoneSrv { mgr: ZoneMgr, ops: InitOps, plat: PlatOps, vmm: VmmOps, admin: bool }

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
                match self.vmm.create(req.word(1).max(1)) {
                    Ok(vm) => match self.mgr.set_zone_vm(zone, vm) {
                        Ok(()) => reply(Ok(vm)),
                        Err(er) => reply(Err(er)),
                    },
                    Err(er) => reply(Err(er)),
                }
            }
            zone::OP_ZONE_VM_RUN => {
                // word0 = zone, word1 = entry RIP -> exit reason (0 = no VM).
                let zone = req.word(0) as usize;
                let vm = self.mgr.zone_vm(zone);
                if vm == u64::MAX { return reply(Err(errno::ENOENT)); }
                reply(self.vmm.run(vm, req.word(1)))
            }
            zone::OP_ZONE_VM_DESTROY => {
                // word0 = zone: destroy its VM and clear the binding.
                if !admin { return reply(Err(errno::EACCES)); }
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
        if ep == 0 || reply_cap == 0 || ctl_ep == 0 {
            e::console_write(b"[zoned] missing caps\n");
            e::exit(1);
        }
        let srv = ZoneSrv { mgr: ZoneMgr::new(), ops: InitOps { ep: ctl_ep },
                            plat: PlatOps { ep: plat_ep }, vmm: VmmOps { ep: vmm_ep },
                            admin: false };
        session::serve(ep, reply_cap, srv);
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zoned] panic\n");
    e::exit(127)
}
