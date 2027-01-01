//! zoneprobe — QEMU regression for the coreland zone manager (zonemgr).
//!
//! Exercises the zone-ctl (badge 1) and zone-admin-ctl (badge 2) endpoints:
//!   * PING both endpoints;
//!   * admin sets a zone quota (2) and reads it back;
//!   * spawn two manifest `timer` instances in zone 0 (quota 2) -> both ok;
//!   * the third spawn must fail ENOSPC (quota enforced);
//!   * kill one, spawn again -> succeeds;
//!   * a non-admin call to SET_QUOTA is denied EACCES;
//!   * privileged op (UPDATE_FRAG) on the plain endpoint is denied;
//!   * killing a pid that belongs to zone 0 from zone 1 is denied EACCES;
//!   * status reports (live, quota, generation).
//! Prints ZONEPROBE_OK / ZONEPROBE_FAIL.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
mod service;

use easyrt as e;
use easy_svc::zone::{self, IF_ZONE_ADMIN_CTL, IF_ZONE_CTL};
use easy_svc::{initctl, ipc, session, startup};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn fail(what: &[u8]) -> ! {
    e::console_write(b"[zoneprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nZONEPROBE_FAIL\n");
    e::exit(1)
}

/// Call the zone manager on `ep` (badge distinguishes the endpoint).
/// `words[0]` is the zone index; the rest follow. Every zonemgr op takes the
/// zone index in word0.
fn call(ep: u64, op: u32, zone: u64, words: &[u64]) -> session::Reply {
    let mut w = [0u64; 4];
    w[0] = zone;
    for i in 0..words.len().min(3) { w[1 + i] = words[i]; }
    let m = unsafe { ipc::call(ep, op as u64, &w[..1 + words.len().min(3)], &[]) };
    session::Reply(m.get(0))
}
fn ok(v: session::Reply) -> Result<u64, u32> { if v.is_err() { Err(v.errno()) } else { Ok(v.value()) } }

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] zone-ctl, [3] zone-admin-ctl.
        let ctl = startup::cap_slot(2).unwrap_or(0);
        let admin = startup::cap_slot(3).unwrap_or(0);
        if ctl == 0 || admin == 0 { fail(b"missing zone caps"); }
        // PING both.
        if call(admin, zone::OP_PING, 0, &[]).value() != 0x5a4f4e45 { fail(b"admin ping"); }
        if call(ctl, zone::OP_PING, 0, &[]).value() != 0x5a4f4e45 { fail(b"ctl ping"); }

        // Admin sets quota 2 for zone 0 and reads it back.
        if call(admin, zone::OP_SET_QUOTA, 0, &[2]).is_err() { fail(b"set quota"); }
        if call(admin, zone::OP_QUOTA, 0, &[]).value() != 2 { fail(b"get quota"); }

        // The plain zone-ctl cap is badged 1: privileged ops are denied EACCES
        // (the admin cap is badged 2; only admins get it from the manifest).
        if call(ctl, zone::OP_SET_QUOTA, 0, &[9]).errno() != easy_svc::errno::EACCES {
            fail(b"non-admin set quota allowed");
        }
        if call(ctl, zone::OP_QUOTA, 0, &[]).errno() != easy_svc::errno::EACCES {
            fail(b"non-admin quota allowed");
        }
        if call(ctl, zone::OP_UPDATE_FRAG, 0, &[]).errno() != easy_svc::errno::EACCES {
            fail(b"non-admin update_frag allowed");
        }

        // Spawn two timers in zone 0.
        let nh = initctl::name_hash(b"timerd") as u64;
        let p1 = match ok(call(admin, zone::OP_SPAWN, 0, &[nh])) { Ok(v) => v, Err(_) => fail(b"spawn #1") };
        let p2 = match ok(call(admin, zone::OP_SPAWN, 0, &[nh])) { Ok(v) => v, Err(_) => fail(b"spawn #2") };
        if p1 == p2 { fail(b"duplicate pid"); }
        // Third spawn exceeds quota 2 -> ENOSPC.
        if call(admin, zone::OP_SPAWN, 0, &[nh]).errno() != easy_svc::errno::ENOSPC {
            fail(b"quota not enforced");
        }
        // Kill one, then spawn succeeds again.
        if call(admin, zone::OP_KILL, 0, &[p1]).is_err() { fail(b"kill p1"); }
        let p3 = match ok(call(admin, zone::OP_SPAWN, 0, &[nh])) { Ok(v) => v, Err(_) => fail(b"spawn after kill") };
        if p3 == p2 { fail(b"duplicate pid"); }
        // Kill p2 from zone 1 -> EACCES (pid belongs to zone 0).
        if call(admin, zone::OP_KILL, 1, &[p2]).errno() != easy_svc::errno::EACCES {
            fail(b"cross-zone kill allowed");
        }
        // Admin bumps the fragment generation; status reflects (live, quota, gen).
        if call(admin, zone::OP_UPDATE_FRAG, 0, &[]).value() != 1 { fail(b"update frag gen"); }
        let st = call(admin, zone::OP_STATUS, 0, &[]);
        if st.is_err() { fail(b"status"); }
        let v = st.value();
        let live = v & 0xffff; let quota = (v >> 16) & 0xffff; let gen = (v >> 48) & 0xffff;
        if live != 2 || quota != 2 || gen != 1 {
            e::console_write(b"[zoneprobe] live="); put_num(live);
            e::console_write(b" quota="); put_num(quota);
            e::console_write(b" gen="); put_num(gen);
            e::console_write(b"\n");
            fail(b"status mismatch");
        }
        // Clean up remaining instances (all of zone 0's pids) so the 8-slot
        // dynamic table in init is free for the later dynprobe spawns.
        let _ = call(admin, zone::OP_KILL, 0, &[p2]);
        let _ = call(admin, zone::OP_KILL, 0, &[p3]);

        // P0-2: shared evaluator plan (IF_RECONFIG) + zoned OP_RECONFIG.
        // zoned received the linuxserver IF_RECONFIG endpoint (optional,
        // startup slot 5). Query the plan for zone 3 (published by the guest
        // reconfigured through the RECONF_PLAN_SET bridge ioctl) and reconcile
        // zone 3's dynamic instances from it.
        // P0-2: zoned OP_RECONFIG reconciles zone 3's dynamic instances from
        // the desired plan (static ZONE_RECONFIG_PLAN=3=timerd when no
        // evaluator is attached). Admin only; idempotent; DESTROY_ZONE frees
        // the spawned instance again.
        if call(ctl, zone::OP_RECONFIG, 3, &[]).errno() != easy_svc::errno::EACCES {
            fail(b"non-admin reconfig allowed");
        }
        // The shared evaluator (reconfigured) publishes its per-zone plan
        // asynchronously through linuxserver: retry the reconcile until the
        // plan for zone 3 is visible (spawned == 1).
        let mut sp = 0u64; let mut kl = 0u64;
        for _ in 0..4000 {
            let r = call(admin, zone::OP_RECONFIG, 3, &[]);
            if r.is_err() { fail(b"OP_RECONFIG"); }
            let v = r.value();
            sp = v & 0xffff; kl = (v >> 16) & 0xffff;
            if sp != 0 || kl != 0 { break; }
            unsafe { e::yield_now(); }
        }
        if sp != 1 || kl != 0 {
            e::console_write(b"[zoneprobe] reconfig spawned="); put_num(sp);
            e::console_write(b" killed="); put_num(kl);
            e::console_write(b"\n");
            fail(b"OP_RECONFIG spawn count");
        }
        let r2 = call(admin, zone::OP_RECONFIG, 3, &[]);
        if r2.is_err() { fail(b"OP_RECONFIG #2"); }
        let v2 = r2.value();
        if (v2 & 0xffff) != 0 || ((v2 >> 16) & 0xffff) != 0 { fail(b"OP_RECONFIG not idempotent"); }
        if call(admin, zone::OP_DESTROY_ZONE, 3, &[]).is_err() { fail(b"DESTROY_ZONE 3"); }
        // Per-zone configuration fragments: zone 2 may have its own desired
        // plan (replicas = 2 in the evaluator's zone-2 configuration). When no
        // plan exists for zone 2 (static fallback in run_qemu) this reconciles
        // to 0 instances and reports spawned=0.
        let mut z2sp = 0u64; let mut z2kl = 0u64;
        for _ in 0..20000 {
            let r = call(admin, zone::OP_RECONFIG, 2, &[]);
            if r.is_err() { fail(b"OP_RECONFIG zone 2"); }
            let v = r.value();
            z2sp = v & 0xffff; z2kl = (v >> 16) & 0xffff;
            if z2sp != 0 || z2kl != 0 { break; }
            unsafe { e::yield_now(); }
        }
        e::console_write(b"[zoneprobe] zone2 spawned="); put_num(z2sp);
        e::console_write(b" killed="); put_num(z2kl);
        e::console_write(b"\n");
        if z2sp == 2 {
            // The evaluator's zone-2 fragment requests 2 replicas: idempotent
            // second reconcile and destroy cleanup.
            let r2 = call(admin, zone::OP_RECONFIG, 2, &[]);
            if r2.is_err() { fail(b"OP_RECONFIG zone 2 #2"); }
            let v2 = r2.value();
            if (v2 & 0xffff) != 0 || ((v2 >> 16) & 0xffff) != 0 { fail(b"OP_RECONFIG zone 2 not idempotent"); }
            if call(admin, zone::OP_DESTROY_ZONE, 2, &[]).is_err() { fail(b"DESTROY_ZONE 2"); }
            // Give the killed instances a moment to be reaped before the VM
            // checks (the dynamic spawn table is shared).
            for _ in 0..2000 { unsafe { e::yield_now(); } }
        }
        e::console_write(b"[zoneprobe] reconfigure plan ok\n");
        // P1.2 IOMMU domain x zone: bind a DMA domain (rid) to zone 2, then
        // destroy the zone. On a platform with an IOMMU the platformd
        // OP_DOMAIN_DESTROY for an unbound rid returns ENOENT (zoned ignores
        // it and reports torn=1); without an IOMMU there is no platform cap
        // and torn=1 as well. The zone is gone afterwards (status EINVAL).
        // Use a rid not in the platform inventory (0x7f8) so the probe never
        // tears down a live virtio device's DMA domain on q35.
        if call(ctl, zone::OP_BIND_DOMAIN, 2, &[0x7f8]).errno() != easy_svc::errno::EACCES {
            fail(b"non-admin bind domain allowed");
        }
        if call(admin, zone::OP_BIND_DOMAIN, 2, &[0x7f8]).is_err() { fail(b"bind domain"); }
        if call(admin, zone::OP_BIND_DOMAIN, 9, &[0x7f8]).errno() != easy_svc::errno::EINVAL {
            fail(b"bind domain bad zone");
        }
        let dr = match ok(call(admin, zone::OP_DESTROY_ZONE, 2, &[])) { Ok(v) => v, Err(_) => fail(b"destroy zone") };
        if (dr >> 32) != 1 { fail(b"zone domain not torn down"); }
        if call(admin, zone::OP_STATUS, 2, &[]).errno() != easy_svc::errno::EINVAL {
            fail(b"zone still alive after destroy");
        }
        // A destroyed zone can be re-created by a later bind; clean it up.
        let _ = call(admin, zone::OP_BIND_DOMAIN, 2, &[0x7f8]);
        let _ = call(admin, zone::OP_DESTROY_ZONE, 2, &[]);
        // P3.1 zone VM backend: zoned proxies the optional IF_VMM cap (vmmd).
        // On x86_64 (vmmd guest = cpuid at RIP 0 -> exit 10, hlt at RIP 2 ->
        // exit 12) create a VM for zone 3, run it twice, destroy it. On
        // non-x86_64 (or a build without IF_VMM) the call returns ENOSYS.
        let r = call(admin, zone::OP_ZONE_VM_CREATE, 3, &[1]);
        if r.is_err() {
            if r.errno() != easy_svc::errno::ENOSYS { fail(b"zone vm create"); }
            e::console_write(b"[zoneprobe] no VMM backend (ENOSYS); zone VM skipped\n");
        } else {
            let vm = r.value();
            if call(admin, zone::OP_ZONE_VM_RUN, 3, &[0]).value() != 10 { fail(b"zone vm run cpuid"); }
            if call(admin, zone::OP_ZONE_VM_RUN, 3, &[2]).value() != 12 { fail(b"zone vm run hlt"); }
            if call(ctl, zone::OP_ZONE_VM_CREATE, 3, &[1]).errno() != easy_svc::errno::EACCES {
                fail(b"non-admin zone vm create allowed");
            }
            if call(admin, zone::OP_ZONE_VM_DESTROY, 3, &[]).is_err() { fail(b"zone vm destroy"); }
            if call(admin, zone::OP_ZONE_VM_RUN, 3, &[0]).errno() != easy_svc::errno::ENOENT {
                fail(b"zone vm run after destroy");
            }
            let _ = vm;
            e::console_write(b"[zoneprobe] zone vm backend ok\n");
        }
        // P0: the ZONE_PLAN startup env was applied by zoned at boot: zone 7
        // has quota 3 and a VM (vmmd guest: cpuid at RIP 0 -> exit 10).
        if call(admin, zone::OP_QUOTA, 7, &[]).value() != 3 { fail(b"zone plan quota"); }
        let r = call(admin, zone::OP_ZONE_VM_RUN, 7, &[0]);
        if r.is_err() {
            if r.errno() != easy_svc::errno::ENOSYS { fail(b"zone plan vm run"); }
        } else if r.value() != 10 {
            fail(b"zone plan vm cpuid");
        }
        e::console_write(b"[zoneprobe] zone plan applied (quota 3, vm ok)\n");
        // P1.7 cross-zone authorization: no edge by default (0), an admin
        // declares 0 -> 1 and the check then allows it (1); same zone always
        // allowed; out-of-range zone is EINVAL.
        if call(ctl, zone::OP_CHECK_EDGE, 0, &[1]).value() != 0 { fail(b"edge default denied"); }
        if call(admin, zone::OP_DECLARE, 0, &[1]).is_err() { fail(b"declare edge"); }
        if call(ctl, zone::OP_CHECK_EDGE, 0, &[1]).value() != 1 { fail(b"edge declared allowed"); }
        if call(ctl, zone::OP_CHECK_EDGE, 3, &[3]).value() != 1 { fail(b"same-zone edge allowed"); }
        if call(ctl, zone::OP_CHECK_EDGE, 0, &[9]).errno() != easy_svc::errno::EINVAL { fail(b"edge bad zone"); }
        e::console_write(b"[zoneprobe] cross-zone edge check ok\n");
        // POSIX gap 10.4: cross-zone signal authorization. A signal 0 -> 1
        // needs the declared edge (0 -> 1 was declared above); a signal to an
        // undeclared zone (0 -> 2) is EPERM; the target zone takes the queued
        // signal (OP_ZONE_SIGNAL_TAKE -> signal number).
        if call(admin, zone::OP_ZONE_SIGNAL, 0, &[1, 7, 15]).value() != 1 { fail(b"signal 0->1 denied"); }
        if call(admin, zone::OP_ZONE_SIGNAL_TAKE, 1, &[]).value() != 15 { fail(b"signal take 1"); }
        if call(admin, zone::OP_ZONE_SIGNAL, 0, &[2, 7, 15]).errno() != easy_svc::errno::EPERM { fail(b"signal 0->2 allowed"); }
        if call(ctl, zone::OP_ZONE_SIGNAL, 0, &[1, 7, 9]).errno() != easy_svc::errno::EACCES { fail(b"non-admin signal allowed"); }
        e::console_write(b"[zoneprobe] cross-zone signal auth ok\n");
        e::console_write(b"[zoneprobe] zone spawn/kill/quota/gen ok\n");
        e::console_write(b"ZONEPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zoneprobe] panic\nZONEPROBE_FAIL\n");
    e::exit(127)
}
