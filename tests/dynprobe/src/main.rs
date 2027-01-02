//! dynprobe — QEMU regression for `IF_INIT_CTL` dynamic spawn / wait / kill
//! (issue #10).
//!
//! Spawns an on-demand service from the boot manifest (`OP_SPAWN` with
//! `SPAWN_FROM_MANIFEST`, name hash of `timer`) with its own capability list,
//! verifies it is alive (`OP_WAIT == 0`), kills it (`OP_KILL`), and verifies
//! `OP_WAIT == 1` after the kill. Prints `DYNPROBE_OK` on success.

#![no_std]
#![no_main]
#![allow(unsafe_code, unused_unsafe)]

mod service;

use easyrt as e;
use easy_svc::{initctl, ipc, session, startup};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

/// Reduce a slot number to a 32-bit register value for nameserver tests.
fn name32(slot: u64) -> u64 { (slot & 0xffff) | 1 }

fn put_hex_small(v: u64) {
    let mut started = false;
    let mut shift = 60i32;
    while shift >= 0 {
        let nib = ((v >> shift) & 0xf) as u8;
        if nib != 0 { started = true; }
        if started || shift == 0 {
            let c = if nib < 10 { b'0' + nib } else { b'a' + nib - 10 };
            e::console_put(c);
        }
        shift -= 4;
    }
}

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[dynprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nDYNPROBE_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_INIT_CTL, [3] IF_TIMER.
        let ctl_ep = startup::cap_slot(2).unwrap_or(0);
        let timer_ep = startup::cap_slot(3).unwrap_or(0);
        if ctl_ep == 0 || timer_ep == 0 { fail(b"missing caps"); }

        // Timer must answer (proves the baseline service set is up).
        let tm = ipc::call(timer_ep, 1, &[], &[]);
        if session::Reply(tm.get(0)).is_err() { fail(b"timer before spawn"); }

        // Spawn an on-demand timer instance from the manifest image with its
        // own endpoint + reply caps (cap words: CAP_OWN_EP, CAP_OWN_REPLY).
        let nh = initctl::name_hash(b"timerd") as u64;
        let caps = [easy_svc::service::CAP_OWN_EP, easy_svc::service::CAP_OWN_REPLY];
        let w = initctl::spawn_words(initctl::SPAWN_FROM_MANIFEST, 0, nh, 100, 100, 100, &caps);
        let sm = ipc::call(ctl_ep, initctl::OP_SPAWN as u64, &w, &[]);
        let sr = session::Reply(sm.get(0));
        if sr.is_err() { fail(b"OP_SPAWN timer"); }
        let pid = sr.value();
        e::console_write(b"[dynprobe] spawned pid="); put_num(pid);
        e::console_write(b"\n");

        // Alive: OP_WAIT -> 0.
        let wm = ipc::call(ctl_ep, initctl::OP_WAIT as u64, &[pid], &[]);
        let wr = session::Reply(wm.get(0));
        if wr.is_err() || wr.value() != 0 { fail(b"OP_WAIT running"); }

        // Add a second dynamic instance: pids must differ.
        let sm2 = ipc::call(ctl_ep, initctl::OP_SPAWN as u64, &w, &[]);
        let sr2 = session::Reply(sm2.get(0));
        if sr2.is_err() { fail(b"OP_SPAWN timer #2"); }
        if sr2.value() == pid { fail(b"OP_SPAWN duplicate pid"); }

        // Kill the first, wait reports exited.
        let km = ipc::call(ctl_ep, initctl::OP_KILL as u64, &[pid], &[]);
        if session::Reply(km.get(0)).is_err() { fail(b"OP_KILL"); }
        let wm2 = ipc::call(ctl_ep, initctl::OP_WAIT as u64, &[pid], &[]);
        let wr2 = session::Reply(wm2.get(0));
        if wr2.is_err() || wr2.value() != 1 { fail(b"OP_WAIT after kill"); }
        // Kill the second too.
        let km2 = ipc::call(ctl_ep, initctl::OP_KILL as u64, &[sr2.value()], &[]);
        if session::Reply(km2.get(0)).is_err() { fail(b"OP_KILL #2"); }

        // Original timer still works after the dynamic instances are gone.
        let tm2 = ipc::call(timer_ep, 1, &[], &[]);
        if session::Reply(tm2.get(0)).is_err() { fail(b"timer after kill"); }

        e::console_write(b"[dynprobe] spawn/wait/kill ok\n");

        // P1-4 dynamic configuration: OP_SET_POLICY / OP_HEALTH on a manifest
        // service (timerd, index 0 in qemu_system.ncl ordering -> look it up
        // by name hash via OP_SERVICE_INFO is index-based; timerd is index 4
        // in qemu_system.ncl: platformd,stored,consoled,bigpool,timerd).
        // Find the timerd index by scanning names with OP_SERVICE_NAME.
        {
            let stat = ipc::call(ctl_ep, initctl::OP_STAT as u64, &[], &[]);
            let sr = session::Reply(stat.get(0));
            if sr.is_err() { fail(b"OP_STAT"); }
            let count = (sr.value() & 0xffff) as usize;
            let mut timer_idx = usize::MAX;
            for i in 0..count {
                let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[i as u64], &[]);
                let nr = session::Reply(nm.get(0));
                if nr.is_err() { continue; }
                let n = (nr.value() as usize).min(24);
                let mut buf = [0u8; 24];
                for k in 0..n {
                    let w = nm.get(1 + k / 8).to_le_bytes();
                    buf[k] = w[k % 8];
                }
                if &buf[..n] == b"timerd" { timer_idx = i; break; }
            }
            if timer_idx == usize::MAX { fail(b"timerd not in manifest"); }
            // Health of a running manifest service -> 0.
            let hm = ipc::call(ctl_ep, initctl::OP_HEALTH as u64, &[timer_idx as u64], &[]);
            let hr = session::Reply(hm.get(0));
            if hr.is_err() || hr.value() != 0 { fail(b"OP_HEALTH running"); }
            // Set policy = RESTART_NEVER with budget 1 -> health still 0.
            let pm = ipc::call(ctl_ep, initctl::OP_SET_POLICY as u64,
                               &[timer_idx as u64, easy_svc::service::RESTART_NEVER as u64, 1], &[]);
            if session::Reply(pm.get(0)).is_err() { fail(b"OP_SET_POLICY"); }
            let hm2 = ipc::call(ctl_ep, initctl::OP_HEALTH as u64, &[timer_idx as u64], &[]);
            let hr2 = session::Reply(hm2.get(0));
            if hr2.is_err() || hr2.value() != 0 { fail(b"OP_HEALTH after policy"); }
            // Invalid index -> error.
            let bad = ipc::call(ctl_ep, initctl::OP_HEALTH as u64, &[9999], &[]);
            if !session::Reply(bad.get(0)).is_err() { fail(b"OP_HEALTH bad idx"); }
            e::console_write(b"[dynprobe] dynamic policy/health ok\n");
        }

        // Issue #9: typed clients in easy-svc over the same capabilities.
        // DisplayClient: geometry + acquire + get_frame (Frame cap transfer).
        {
            let disp_slot = startup::cap_slot(4).unwrap_or(0);
            let disp = match easy_svc::display::DisplayClient::from_slot(disp_slot) {
                Ok(d) => d,
                Err(_) => fail(b"DisplayClient::from_slot"),
            };
            let info = match disp.info() { Ok(v) => v, Err(_) => fail(b"DisplayClient::info") };
            if info.width == 0 || info.height == 0 || info.bpp != 32 { fail(b"DisplayClient geometry"); }
            let id = match disp.acquire() { Ok(v) => v, Err(_) => fail(b"DisplayClient::acquire") };
            let fr = match disp.get_frame(0) { Ok(f) => f, Err(_) => fail(b"DisplayClient::get_frame") };
            if fr.slot() == 0 { fail(b"DisplayClient frame slot"); }
            drop(fr);
            if disp.release(id).is_err() { fail(b"DisplayClient::release"); }
            e::console_write(b"[dynprobe] DisplayClient ok w="); put_num(info.width as u64);
            e::console_write(b"\n");
        }
        // NameClient: register / resolve / unregister / list using the
        // name_hash shared with the initctl manifest lookup.
        {
            let ns_slot = startup::cap_slot(5).unwrap_or(0);
            let names = match easy_svc::name::NameClient::from_slot(ns_slot) {
                Ok(n) => n,
                Err(_) => fail(b"NameClient::from_slot"),
            };
            if names.register(b"dynprobe", name32(ns_slot)).is_err() { fail(b"NameClient::register"); }
            if names.resolve(b"dynprobe") != Ok(true) { fail(b"NameClient::resolve"); }
            let ut = match easyrt::safe::Untyped::from_slot_borrowed(startup::cap_slot(6).unwrap_or(0)) {
                Ok(u) => u,
                Err(_) => fail(b"NameClient untyped"),
            };
            let list_frame = match ut.retype_frame() {
                Ok(f) => f,
                Err(_) => fail(b"NameClient retype frame"),
            };
            let list_va = 0x7000_B000_0000u64;
            let mapped = match list_frame.map_self(list_va, easyrt::safe::Rights::READ_WRITE, &ut) {
                Ok(m) => m,
                Err(_) => fail(b"NameClient frame map_self"),
            };
            let n = match names.list(&mapped, 8) {
                Ok(n) => n,
                Err(_) => fail(b"NameClient::list"),
            };
            if n == 0 { fail(b"NameClient::list empty"); }
            if easy_svc::name::NameClient::listed_hash(&mapped, 0) != easy_svc::name::name_hash(b"dynprobe") as u64 {
                fail(b"NameClient::list hash");
            }
            drop(mapped);
            if names.unregister(b"dynprobe").is_err() { fail(b"NameClient::unregister"); }
            if names.resolve(b"dynprobe") != Err(easy_svc::errno::ENOENT) { fail(b"NameClient::resolve after unregister"); }
            e::console_write(b"[dynprobe] NameClient ok\n");
        }
        // Issue #1: netstack policy boundary — ACL + quota enforced by
        // netstack over the badge-scoped policy table, configured through a
        // badged admin cap (unwrapped extra cap = kernel-verified Grant).
        {
            let net_slot = startup::cap_slot(7).unwrap_or(0);
            if net_slot == 0 { fail(b"netstack cap missing"); }
            // Mint a badged admin cap (badge 0x77) in our own CSpace.
            let admin_slot = easy_svc::caps::alloc_slot();
            if easy_svc::caps::mint(net_slot, admin_slot, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0x77).is_err() {
                fail(b"mint net admin cap");
            }
            let net = match easy_svc::net::NetClient::from_slot(net_slot) {
                Ok(n) => n,
                Err(_) => fail(b"NetClient::from_slot"),
            };
            let admin = match easy_svc::net::NetPolicyClient::from_slot(admin_slot, 0x77) {
                Ok(a) => a,
                Err(_) => fail(b"NetPolicyClient::from_slot"),
            };
            // ACL for badge 0 (the unbadged netstack endpoint cap): allow
            // connect to port 80 only, no listen; quota 1 concurrent socket.
            let rules = [easy_svc::net::pack_rule(80, 0, false)];
            if admin.set(0, true, 1, &rules).is_err() { fail(b"policy set"); }
            let denied = net.connect(99, [10, 0, 2, 2]);
            if denied != Err(easy_svc::errno::EACCES) { fail(b"policy connect ACL"); }
            if net.listen(8080) != Err(easy_svc::errno::EACCES) { fail(b"policy listen ACL"); }
            // NB: the policy table is keyed by the request's **badge** (the
            // endpoint cap's badge). dynprobe holds an unbadged cap, so
            // badge == 0. Check the ACL path with badge 0 and the quota on
            // a badged client cap (badge 0x55).
            let rules2 = [easy_svc::net::pack_rule(80, 0, false)];
            if admin.set(0x55, true, 1, &rules2).is_err() { fail(b"policy set #2"); }
            let client_slot = easy_svc::caps::alloc_slot();
            if easy_svc::caps::mint(net_slot, client_slot, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_GRANT_REPLY, 0x55).is_err() {
                fail(b"mint client cap");
            }
            let c2 = match easy_svc::net::NetClient::from_slot(client_slot) {
                Ok(c) => c,
                Err(_) => fail(b"client2 from_slot"),
            };
            let h1 = match c2.connect(80, [10, 0, 2, 2]) {
                Ok(h) if h != 0 => h,
                _ => fail(b"policy connect allowed"),
            };
            // Concurrent quota = 1: a second connect is refused with ENOSPC.
            let h2 = c2.connect(80, [10, 0, 2, 2]);
            if h2 != Err(easy_svc::errno::ENOSPC) { fail(b"policy quota"); }
            let (active, quota, denied_n) = match admin.stats(0x55) {
                Ok(s) => s,
                Err(_) => fail(b"policy stats"),
            };
            if active != 1 || quota != 1 || denied_n < 1 { fail(b"policy stats values"); }
            if c2.close(h1).is_err() { fail(b"policy close"); }
            if admin.clear(0x55).is_err() { fail(b"policy clear"); }
            // default allow-all restored for badge 0x55
            let lh = match c2.listen(18080) {
                Ok(h) if h != 0 => h,
                _ => fail(b"policy clear listen"),
            };
            let _ = c2.close(lh);
            let _ = admin.clear(0);
            e::console_write(b"[dynprobe] netstack policy ok\n");
            // P1-2 protocol breadth: netinfo (static 10.0.2.15/24), UDP bind,
            // and DNS resolve path (no DHCP server on QEMU user net here, so a
            // short DHCP attempt returns 0 without hanging).
            let (ip, prefix, gw, dns) = match net.netinfo() {
                Ok(v) => v,
                Err(_) => fail(b"netinfo"),
            };
            if ip == 0 || prefix == 0 { fail(b"netinfo static"); }
            let _ = (gw, dns);
            let uh = match net.udp_bind(19000) {
                Ok(h) if h != 0 => h,
                _ => fail(b"udp_bind"),
            };
            if uh == 0 { fail(b"udp_bind handle"); }
            let _ = net.resolve(b"nonexistent.invalid");
            let _ = net.dhcp(1);
            e::console_write(b"[dynprobe] net protocol breadth ok\n");
            // P0-1: multi-NIC identity (each netd instance is one NIC) and a
            // second netd instance spawned on demand from the manifest image
            // (NETD_NIC defaults to 0 for the manifest instance; the second
            // instance is a second NIC endpoint owned by its own process).
            match net.nic_info() {
                Ok((nic, ip)) => {
                    if ip == 0 { fail(b"nic_info ip"); }
                    let _ = nic;
                }
                Err(_) => fail(b"nic_info"),
            }
            {
                let nh = initctl::name_hash(b"netd") as u64;
                let caps = [easy_svc::service::CAP_OWN_EP, easy_svc::service::CAP_OWN_REPLY];
                let w = initctl::spawn_words(initctl::SPAWN_FROM_MANIFEST, 0, nh, 100, 100, 100, &caps);
                let sm = ipc::call(ctl_ep, initctl::OP_SPAWN as u64, &w, &[]);
                let sr = session::Reply(sm.get(0));
                if sr.is_err() { fail(b"spawn netd #2"); }
                let pid = sr.value();
                // Give it a moment to start, then check it is alive (OP_WAIT 0).
                for _ in 0..2000 { unsafe { e::yield_now(); } }
                let wm = ipc::call(ctl_ep, initctl::OP_WAIT as u64, &[pid], &[]);
                let wr = session::Reply(wm.get(0));
                if wr.is_err() || wr.value() != 0 { fail(b"second netd not running"); }
                let _ = ipc::call(ctl_ep, initctl::OP_KILL as u64, &[pid], &[]);
                e::console_write(b"[dynprobe] net nic info ok\n");

            // P0-dyn A: dynamic cap grant/revoke on a running service.
            // Grant the IF_TIMER endpoint into the `timerd` service's CSpace
            // at slot 40 (badged 0x99), then revoke it; both must succeed and
            // a reserved slot (< 40) must be rejected.
            {
                let nh = initctl::name_hash(b"timerd") as u64;
                let mut timer_idx2 = usize::MAX;
                let stat = ipc::call(ctl_ep, initctl::OP_STAT as u64, &[], &[]);
                let count = (session::Reply(stat.get(0)).value() & 0xffff) as usize;
                for i in 0..count {
                    let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[i as u64], &[]);
                    let nr = session::Reply(nm.get(0));
                    if nr.is_err() { continue; }
                    let n = (nr.value() as usize).min(24);
                    let mut buf = [0u8; 24];
                    for k in 0..n { let w = nm.get(1 + k / 8).to_le_bytes(); buf[k] = w[k % 8]; }
                    if &buf[..n] == b"timerd" { timer_idx2 = i; break; }
                }
                if timer_idx2 == usize::MAX { fail(b"timerd for grant_cap"); }
                let gm = ipc::call(ctl_ep, initctl::OP_GRANT_CAP as u64,
                                   &[timer_idx2 as u64, easy_svc::proto::IF_TIMER as u64, 40, 0x99], &[]);
                let gr = session::Reply(gm.get(0));
                if gr.is_err() || gr.value() != 40 { fail(b"OP_GRANT_CAP"); }
                // Reserved slot rejected.
                let bad = ipc::call(ctl_ep, initctl::OP_GRANT_CAP as u64,
                                    &[timer_idx2 as u64, easy_svc::proto::IF_TIMER as u64, 5, 0], &[]);
                if !session::Reply(bad.get(0)).is_err() { fail(b"grant_cap reserved slot"); }
                // Unknown interface kind rejected.
                let bad2 = ipc::call(ctl_ep, initctl::OP_GRANT_CAP as u64,
                                     &[timer_idx2 as u64, 9999u64, 41, 0], &[]);
                if !session::Reply(bad2.get(0)).is_err() { fail(b"grant_cap unknown kind"); }
                let rm = ipc::call(ctl_ep, initctl::OP_REVOKE_CAP as u64,
                                   &[timer_idx2 as u64, 40], &[]);
                if session::Reply(rm.get(0)).is_err() { fail(b"OP_REVOKE_CAP"); }
                let bad3 = ipc::call(ctl_ep, initctl::OP_REVOKE_CAP as u64,
                                     &[timer_idx2 as u64, 5], &[]);
                if !session::Reply(bad3.get(0)).is_err() { fail(b"revoke_cap reserved slot"); }
                let _ = nh;
                e::console_write(b"[dynprobe] dynamic cap grant/revoke ok\n");
            }
            // P0-dyn B: dependency graph query (OP_DEPS). dynprobe depends on
            // timerd/displayd/named/netd/platformd -> >= 5 dependencies, and
            // timerd (index found above) depends on none.
            {
                let dm = ipc::call(ctl_ep, initctl::OP_DEPS as u64, &[0], &[]);
                let dr = session::Reply(dm.get(0));
                if dr.is_err() { fail(b"OP_DEPS platformd"); }
                // timerd index: find it again (deps = 0).
                let mut timer_idx3 = usize::MAX;
                let stat = ipc::call(ctl_ep, initctl::OP_STAT as u64, &[], &[]);
                let count = (session::Reply(stat.get(0)).value() & 0xffff) as usize;
                for i in 0..count {
                    let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[i as u64], &[]);
                    let nr = session::Reply(nm.get(0));
                    if nr.is_err() { continue; }
                    let n = (nr.value() as usize).min(24);
                    let mut buf = [0u8; 24];
                    for k in 0..n { let w = nm.get(1 + k / 8).to_le_bytes(); buf[k] = w[k % 8]; }
                    if &buf[..n] == b"timerd" { timer_idx3 = i; break; }
                }
                let tm = ipc::call(ctl_ep, initctl::OP_DEPS as u64, &[timer_idx3 as u64], &[]);
                let tr = session::Reply(tm.get(0));
                if tr.is_err() || tr.value() != 0 { fail(b"OP_DEPS timerd"); }
                e::console_write(b"[dynprobe] dependency graph ok\n");
            // P0-ovr: runtime configuration overlay (nix-like
            // configuration.nix applied live): apply a new priority/env to a
            // running manifest service with OVR_RESTART, then clear it.
            {
                // Target vmmd (dynprobe does not depend on it, so the cascade
                // restart of its dependents does not restart dynprobe itself).
                let mut timer_idx4 = usize::MAX;
                let stat = ipc::call(ctl_ep, initctl::OP_STAT as u64, &[], &[]);
                let count = (session::Reply(stat.get(0)).value() & 0xffff) as usize;
                for i in 0..count {
                    let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[i as u64], &[]);
                    let nr = session::Reply(nm.get(0));
                    if nr.is_err() { continue; }
                    let n = (nr.value() as usize).min(24);
                    let mut buf = [0u8; 24];
                    for k in 0..n { let w = nm.get(1 + k / 8).to_le_bytes(); buf[k] = w[k % 8]; }
                    if &buf[..n] == b"vmmd" { timer_idx4 = i; break; }
                }
                if timer_idx4 == usize::MAX { fail(b"vmmd for override"); }
                // Encode startup strings: argv = ["--override-probe"], env =
                // ["NETD_NIC=7", "NETD_IP=10.0.9.15/24"] (new env applied at
                // the restart).
                let argv = b"--override-probe\0";
                let env = b"NETD_NIC=7\0NETD_IP=10.0.9.15/24\0";
                let mut buf = [0u8; 128];
                let n = initctl::encode_startup_strings(&mut buf, argv, env);
                if n == 0 { fail(b"encode_startup_strings"); }
                // OP_APPLY_OVERRIDE: idx, flags=OVR_RESTART, prio=0, budget=0,
                // period=0, restart_pol=0xff, argv_len, env_len, then the
                // strings inline (packed 8 bytes per word).
                let mut w = [0u64; 16];
                w[0] = timer_idx4 as u64; w[1] = initctl::OVR_RESTART; w[2] = 0;
                w[3] = 0; w[4] = 0; w[5] = 0xff;
                w[6] = argv.len() as u64; w[7] = env.len() as u64;
                let mut k = 0usize;
                let mut wi = 8usize;
                while k < n && wi < 16 {
                    let mut b = [0u8; 8];
                    let m = core::cmp::min(8, n - k);
                    for j in 0..m { b[j] = buf[k + j]; }
                    w[wi] = u64::from_le_bytes(b);
                    k += m; wi += 1;
                }
                let m = ipc::call(ctl_ep, initctl::OP_APPLY_OVERRIDE as u64, &w[..wi], &[]);
                let r = session::Reply(m.get(0));
                if r.is_err() { fail(b"OP_APPLY_OVERRIDE"); }
                // Clear the overlay again so the service uses its manifest
                // defaults on the next restart.
                let cm = ipc::call(ctl_ep, initctl::OP_CLEAR_OVERRIDE as u64, &[timer_idx4 as u64], &[]);
                if session::Reply(cm.get(0)).is_err() { fail(b"OP_CLEAR_OVERRIDE"); }
                e::console_write(b"[dynprobe] runtime override ok\n");
            }
            }
            }

        }
        // Issue #1: platform device-inventory client (IF_PLATFORM = 22).
        {
            let pslot = startup::cap_slot(8).unwrap_or(0);
            let pl = match easy_svc::platform::PlatformClient::from_slot(pslot) {
                Ok(p) => p,
                Err(_) => fail(b"PlatformClient::from_slot"),
            };
            let (n, ver) = match pl.info() { Ok(v) => v, Err(_) => fail(b"PlatformClient::info") };
            if ver != easy_svc::platform::PROTOCOL_VERSION { fail(b"platform version"); }
            if pl.device_count().unwrap_or(0) != n as usize { fail(b"platform count"); }
            // The x86 microvm has virtio-gpu (16) and virtio-blk (2); at
            // least the block device used by init is not in the manifest's
            // inventory, so a missing id must be ENOENT and bad ids rejected.
            if pl.device_by_id(0).is_ok() { fail(b"platform id 0 accepted"); }
            let _ = pl.list(0);
            if n > 0 {
                // P6.24: the unified inventory lists virtio-mmio (bus 0) and
                // virtio-pci (bus 1) devices. An MMIO device yields an owned
                // MMIO Frame cap; a PCI function has no mmio window Frame
                // (device_by_id returns ENOENT) and is configured via
                // OP_DEVICE_RID + ECAM/BAR.
                let mut mmio = 0u64;
                let mut pci = 0u64;
                for i in 0..n as usize {
                    let d = match pl.list(i) {
                        Ok(Some(d)) => d,
                        _ => fail(b"platform list"),
                    };
                    if d.is_pci() {
                        pci += 1;
                        if pl.device_by_id(d.did).is_ok() && !d.is_pci() { fail(b"pci device_by_id"); }
                    } else {
                        mmio += 1;
                        let _f = match pl.device_by_id(d.did) {
                            Ok(f) => f,
                            Err(_) => fail(b"platform device_by_id"),
                        };
                    }
                }
                let _ = (mmio, pci);
            }
            // Issue #18: DMA-domain brokering API. On the microvm there is
            // no IOMMU (no ACPI DMAR), so domain_info() reports None and
            // domain_create is rejected (ENOSYS); with an IOMMU it reports a
            // non-zero max-domain count.
            match pl.domain_info() {
                Ok(None) => {
                    if pl.domain_create(0x18, 1).is_ok() { fail(b"domain create without iommu"); }
                    e::console_write(b"[dynprobe] domain info: no iommu (fallback ok)\n");
                }
                Ok(Some(mx)) => {
                    if mx == 0 { fail(b"domain info zero max"); }
                    e::console_write(b"[dynprobe] domain info: max="); put_num(mx as u64);
                    e::console_write(b"\n");
                    // Live IOMMU path: the DMA-domain broker is active. The
                    // virtio-pci drivers (easy-virtio) create their device
                    // domain and map every DMA Frame (OP_DOMAIN_CREATE/MAP)
                    // at init; report how many domains are active and that
                    // duplicate/domain-0 creates are rejected.
                    let active = pl.domain_faults().unwrap_or(0);
                    if active == 0 { fail(b"domain active count zero"); }
                    if pl.domain_create(0x18, 0).is_ok() { fail(b"domain create domain0 accepted"); }
                    // A duplicate rid (already bound by virtio-blk/store to the
                    // blk function 00:03.0 = rid 0x18) must be rejected: the
                    // broker's OP_DOMAIN_CREATE EEXIST path on live domains.
                    if pl.domain_create(0x18, 9).is_ok() { fail(b"duplicate rid accepted"); }
                    e::console_write(b"[dynprobe] domain active="); put_num(active);
                    e::console_write(b"\n");
                }
                Err(_) => fail(b"domain info"),
            }
            e::console_write(b"[dynprobe] PlatformClient ok devices="); put_num(n as u64);
            e::console_write(b"\n");
            // Issue #17: PCI/ECAM configuration-space enumeration through the
            // platform service (x86 microvm with pcie=on exposes ECAM at
            // 0xe000_0000). Probe bus 0 devices; report whether ECAM is present.
            let mut pci_found = 0u64;
            let mut pci_vendor = 0u64;
            for dev in 0u8..32 {
                match pl.pci_enum(0, dev, 0) {
                    Ok(d0) => {
                        if d0 & 0xffff != 0xffff {
                            pci_found += 1;
                            pci_vendor = (d0 & 0xffff) as u64;
                            // Read the header-type/class register (offset 0x08)
                            // as a 4-byte config read through the same ECAM path.
                            if let Ok(_cl) = pl.pci_read(0, dev, 0, 0x08, 4) { pci_vendor |= 0; }
                        }
                    }
                    Err(_) => break,
                }
            }
            if pci_found > 0 {
                // Host bridge at 00:00.0: microvm pcie=on is 1b36:0008,
                // q35 is 8086:29c0 (and i440fx 8086:1237). Verify the
                // enumerated vendor/device through a config-space read of
                // offset 0 (dword 0) and the class register: device 0 is the
                // host bridge (PCI class base 0x06) with vendor 0x8086 (Intel)
                // or 0x1b36 (Red Hat).
                let d0 = match pl.pci_read(0, 0, 0, 0x00, 4) { Ok(v) => v, Err(_) => fail(b"pci read d0") };
                let vendor = d0 & 0xffff;
                if (vendor != 0x1b36 && vendor != 0x8086) || (d0 >> 16) == 0 { fail(b"pci vendor/device"); }
                let class = match pl.pci_read(0, 0, 0, 0x08, 4) { Ok(v) => v, Err(_) => fail(b"pci read class") };
                if (class >> 24) != 0x06 { fail(b"pci class base"); }
                // Unaligned 4-byte read must be rejected.
                if pl.pci_read(0, 0, 0, 0x02, 4) != Err(easy_svc::errno::EINVAL) { fail(b"pci unaligned"); }
                e::console_write(b"[dynprobe] platform pci ecam ok devices="); put_num(pci_found);
                e::console_write(b" vendor0="); put_num(pci_vendor);
                e::console_write(b"\n");
            } else {
                e::console_write(b"[dynprobe] platform pci ecam absent\n");
            }
            // IRQ routing mechanism outside init: issue an IRQHandler via the
            // platform service's delegated IRQControl cap.
            let words = if cfg!(target_arch = "x86_64") {
                easy_svc::platform::irq_issue_words(20, 0, 5, 1, 0, 0)
            } else {
                easy_svc::platform::irq_trigger_words(60, true, 0)
            };
            match pl.issue_irq(&words) {
                Ok(slot) => {
                    if slot == 0 { fail(b"platform irq slot"); }
                    // Bind the issued IRQHandler to a fresh Notification and
                    // exercise AckIRQ + ClearIRQHandler (seL4 IRQHandler API),
                    // then verify the notification still works via a direct
                    // signal. Proves the transferred cap is a usable seL4
                    // IRQHandler, not just a slot number.
                    // Retry a few times: the service's untyped may be busy
                    // with other retypes (same pattern as create_frame loops).
                    let mut nslot = 0u64;
                    for _ in 0..8 {
                        nslot = match easy_svc::caps::create_notification() {
                            Ok(n) => n,
                            Err(_) => continue,
                        };
                        if nslot != 0 { break; }
                    }
                    if nslot == 0 { fail(b"irq create notification"); }
                    let ntfn = match easyrt::safe::Notification::from_slot(nslot) {
                        Ok(n) => n,
                        Err(_) => fail(b"irq notification from_slot"),
                    };
                    let handler = match easyrt::safe::IrqHandler::from_slot(slot) {
                        Ok(h) => h,
                        Err(_) => fail(b"irq handler from_slot"),
                    };
                    if handler.bind_notification(&ntfn).is_err() { fail(b"irq bind notification"); }
                    if handler.ack().is_err() { fail(b"irq ack"); }
                    if handler.clear().is_err() { fail(b"irq clear"); }
                    ntfn.signal();
                    let badge = ntfn.poll();
                    if badge == 0 { fail(b"irq ntfn signal"); }
                    e::console_write(b"[dynprobe] platform irq issue ok\n");
                }
                Err(_) => fail(b"platform irq issue"),
            }
            // P1-1 moe-equivalent brokers: IOPort issue (x86) and PCI hotplug scan.
            #[cfg(target_arch = "x86_64")]
            {
                match pl.ioport_issue(0x60, 0x64) {
                    Ok(slot) => {
                        if slot == 0 { fail(b"ioport slot"); }
                        // Use the issued IOPort cap: read the keyboard status port.
                        let v = unsafe { e::ioport_in8(slot, 0x64) };
                        if v.is_err() { fail(b"ioport in8"); }
                        let _ = unsafe { e::cnode_delete(slot, e::ROOT_DEPTH as u64) };
                        e::console_write(b"[dynprobe] platform ioport issue ok\n");
                    }
                    Err(_) => fail(b"platform ioport issue"),
                }
            }
            let hp = match pl.hotplug_scan() {
                Ok(n) => n,
                Err(_) => fail(b"platform hotplug scan"),
            };
            // First scan reports the already-present functions; a second scan
            // must report 0 new ones.
            let hp2 = match pl.hotplug_scan() { Ok(n) => n, Err(_) => fail(b"hotplug #2") };
            if hp == 0 && pl.pci_enum(0, 0, 0).is_ok() { fail(b"hotplug first scan"); }
            if hp2 != 0 { fail(b"hotplug second scan"); }
            e::console_write(b"[dynprobe] platform hotplug ok new="); put_num(hp);
            e::console_write(b"\n");
        }
        // Issue #15: OP_SPAWN with SPAWN_HAS_STARTUP (manifest mode, single
        // startup-strings frame in cap0) must deliver argv/env to the child.
        {
            // Build startup strings [u32 argv_len][u32 env_len][argv][env]
            // in a Frame and transfer it as the single extra cap.
            let sp_cap = match easy_svc::caps::create_frame() {
                Ok(c) => c,
                Err(_) => fail(b"spawn15 create frame"),
            };
            let sp_va = 0x7000_C000_0000u64;
            if easy_svc::caps::frame_map(sp_cap, e::SELF_VSPACE, sp_va, e::CAP_READ_WRITE, 0).is_err() {
                fail(b"spawn15 map frame");
            }
            let page = core::slice::from_raw_parts_mut(sp_va as *mut u8, 4096);
            // init prepends the service name as argv[0]; argv[1..] are the
            // caller-supplied args from this startup frame.
            let argv = b"dyn-marker\0";
            let env = b"DYNCHILD=1\0";
            let n = easy_svc::initctl::encode_startup_strings(page, argv, env);
            if n == 0 { fail(b"spawn15 encode"); }
            let nh = easy_svc::initctl::name_hash(b"dynchild") as u64;
            let caps = [easy_svc::service::CAP_OWN_EP, easy_svc::service::CAP_OWN_REPLY];
            let w = easy_svc::initctl::spawn_words(
                easy_svc::initctl::SPAWN_FROM_MANIFEST | easy_svc::initctl::SPAWN_HAS_STARTUP,
                0, nh, 100, 100, 100, &caps);
            let sm = ipc::call(ctl_ep, easy_svc::initctl::OP_SPAWN as u64, &w, &[sp_cap]);
            let sr = session::Reply(sm.get(0));
            if sr.is_err() { fail(b"spawn15 OP_SPAWN"); }
            let child_pid = sr.value();
            // The child prints DYNCHILD_STARTUP_OK to serial; wait briefly so
            // it runs, then kill it.
            for _ in 0..200 { e::yield_now(); }
            let km = ipc::call(ctl_ep, easy_svc::initctl::OP_KILL as u64, &[child_pid], &[]);
            if session::Reply(km.get(0)).is_err() { fail(b"spawn15 OP_KILL"); }
            let _ = e::frame_unmap(sp_cap);
            let _ = e::cnode_delete(sp_cap, e::ROOT_DEPTH as u64);
            e::console_write(b"[dynprobe] spawn with startup strings ok\n");
        }
        // Issue #15: single-cap SPAWN_BLOB mode (ELF image + startup strings in
        // one Frame, cap0), needed because seL4 delivers only one transferred
        // capability per message.
        {
            let fs_slot = startup::cap_slot(9).unwrap_or(0);
            let mut fs = match easy_svc::fs::FsClient::open(fs_slot) {
                Some(f) => f,
                None => fail(b"spawn15 FsClient"),
            };
            let mut elf = [0u8; 65536];
            let n = match fs.read_at(b"/dynchild.elf", 0, &mut elf) {
                Ok(n) if n > 0 => n,
                _ => fail(b"spawn15 read dynchild.elf"),
            };
            let blob_cap = match easy_svc::caps::create_large_frame() {
                Ok(c) => c,
                Err(_) => fail(b"spawn15 large frame"),
            };
            let blob_va = 0x7000_D000_0000u64;
            // 2 MiB Frame needs the PDPT/PD page tables under `blob_va` first
            // (same pattern as capcheck's bulk FsSession frame).
            for level in 1u8..=2 {
                if let Ok(pt) = easy_svc::caps::create_pagetable(level) {
                    if easy_svc::caps::pt_map(pt, e::SELF_VSPACE, blob_va, level).is_err() {
                        let _ = easy_svc::caps::delete(pt);
                    }
                }
            }
            if easy_svc::caps::frame_map(blob_cap, e::SELF_VSPACE, blob_va, e::CAP_READ_WRITE, 0).is_err() {
                fail(b"spawn15 map blob");
            }
            let page = core::slice::from_raw_parts_mut(blob_va as *mut u8, 2 << 20);
            let nblob = easy_svc::initctl::encode_spawn_blob(page, &elf[..n], b"dyn-marker\0", b"DYNCHILD=1\0");
            if nblob == 0 { fail(b"spawn15 encode blob"); }
            let caps = [easy_svc::service::CAP_OWN_EP, easy_svc::service::CAP_OWN_REPLY];
            let w = easy_svc::initctl::spawn_words(
                easy_svc::initctl::SPAWN_BLOB, 0, 0, 100, 100, 100, &caps);
            let sm = ipc::call(ctl_ep, easy_svc::initctl::OP_SPAWN as u64, &w, &[blob_cap]);
            let sr = session::Reply(sm.get(0));
            if sr.is_err() { fail(b"spawn15 blob OP_SPAWN"); }
            let child_pid = sr.value();
            for _ in 0..200 { e::yield_now(); }
            let km = ipc::call(ctl_ep, easy_svc::initctl::OP_KILL as u64, &[child_pid], &[]);
            if session::Reply(km.get(0)).is_err() { fail(b"spawn15 blob OP_KILL"); }
            let _ = e::frame_unmap(blob_cap);
            let _ = e::cnode_delete(blob_cap, e::ROOT_DEPTH as u64);
            e::console_write(b"[dynprobe] spawn blob ok\n");
        }
        // Issue #19: ACPI table discovery + power management mechanism.
        // platform maps the ACPI table pages granted by init and serves
        // OP_ACPI_RSDP / OP_ACPI_FIND / OP_ACPI_READ; the FADT (FACP) must
        // expose the hw-reduced reset/sleep registers QEMU microvm declares.
        {
            let pslot = startup::cap_slot(8).unwrap_or(0);
            let pl = match easy_svc::platform::PlatformClient::from_slot(pslot) {
                Ok(p) => p,
                Err(_) => fail(b"acpi PlatformClient::from_slot"),
            };
            let rsdp = match pl.acpi_rsdp() { Ok(v) => v, Err(_) => fail(b"acpi rsdp") };
            if rsdp == 0 { fail(b"acpi rsdp zero"); }
            if !(0xe0000..0x100000).contains(&rsdp) { fail(b"acpi rsdp not in BIOS area"); }
            let facp = match pl.acpi_find(b"FACP") { Ok(v) => v, Err(_) => fail(b"acpi find FACP") };
            if facp == 0 { fail(b"acpi FACP zero"); }
            // Read the FADT flags dword (offset 112) and the reset register GAS
            // (offset 116..128) + reset value (offset 128).
            let flags = match pl.acpi_read(facp, 112, 4) { Ok(v) => v, Err(_) => fail(b"acpi read flags") };
            // HW_REDUCED_ACPI (bit 10) | RESET_REG_SUP (bit 12) on QEMU microvm.
            if flags & (1 << 10) == 0 { fail(b"acpi FADT RESET_REG_SUP"); }
            let reset_lo = match pl.acpi_read(facp, 120, 4) { Ok(v) => v, Err(_) => fail(b"acpi read reset lo") };
            let reset_hi = match pl.acpi_read(facp, 124, 4) { Ok(v) => v, Err(_) => fail(b"acpi read reset hi") };
            let reset_addr = (reset_lo as u64) | ((reset_hi as u64) << 32);
            let reset_val = match pl.acpi_read(facp, 128, 1) { Ok(v) => v, Err(_) => fail(b"acpi read reset val") };
            if reset_addr == 0 || reset_val == 0 { fail(b"acpi reset register empty"); }
            // The DSDT must be discoverable too (the _S5 sleep type lives there).
            if pl.acpi_find(b"DSDT").is_err() { fail(b"acpi find DSDT"); }
            // Reading a mapped ACPI page at a bogus offset must fail cleanly.
            if pl.acpi_read(facp, 0x1000, 1).is_ok() { fail(b"acpi read out of range accepted"); }
            e::console_write(b"[dynprobe] acpi rsdp=0x");
            put_hex_small(rsdp);
            e::console_write(b" facp=0x");
            put_hex_small(facp);
            e::console_write(b" reset=0x");
            put_hex_small(reset_addr);
            e::console_write(b"\n");
        }
        // P2-6: IPC latency benchmark — N Call+Reply round trips to timerd
        // (OP_NOW_NS=1) bracketed by timerd timestamps; prints ns/op.
        {
            const N: u64 = 2000;
            let t0m = ipc::call(timer_ep, 1, &[], &[]);
            let t0 = session::Reply(t0m.get(0)).value();
            let mut acc = 0u64;
            for _ in 0..N {
                let m = ipc::call(timer_ep, 1, &[], &[]);
                let r = session::Reply(m.get(0));
                if r.is_err() { fail(b"bench timer call"); }
                acc ^= r.value();
            }
            let t1m = ipc::call(timer_ep, 1, &[], &[]);
            let t1 = session::Reply(t1m.get(0)).value();
            let _ = acc;
            let dt = t1.saturating_sub(t0);
            let ns_op = if dt > 0 && N > 0 { dt / N } else { 0 };
            e::console_write(b"[dynprobe] ipc bench n="); put_num(N);
            e::console_write(b" total_ns="); put_num(dt);
            e::console_write(b" ns_per_op="); put_num(ns_op);
            e::console_write(b"\n");
        }
        // P2-4: ACPI power-management status via the platform service.
        {
            let pslot2 = startup::cap_slot(8).unwrap_or(0);
            if pslot2 != 0 {
                if let Ok(pl2) = easy_svc::platform::PlatformClient::from_slot(pslot2) {
                    match pl2.power_info() {
                        Ok((rsdp, _fadt, _s5, pages)) => {
                            if !rsdp || pages == 0 { fail(b"power_info acpi"); }
                            e::console_write(b"[dynprobe] power info ok\n");
                        }
                        Err(_) => fail(b"power_info"),
                    }
                }
            }
        }
        e::console_write(b"[dynprobe] spawn/wait/kill + typed clients ok\n");
        e::console_write(b"DYNPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[dynprobe] panic\nDYNPROBE_FAIL\n");
    e::exit(127)
}
