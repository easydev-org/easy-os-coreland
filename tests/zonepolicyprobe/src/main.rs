//! zonepolicyprobe — QEMU regression for easy-os-zone's `zone-policy` driving
//! coreland's `zoned` in ring 3 (P0-2).
//!
//! The probe uses the real `zone_policy::ZonedDriver` over the `zoned`
//! admin endpoint (badge 2) with the real policy (`reconcile`, `Workload`):
//!   * declare a zone table (zone 0, quota 2);
//!   * desired 2 replicas of `timerd` -> reconcile spawns 2 live instances
//!     via `zoned` `OP_SPAWN`; `alive` checks `zoned` `OP_ZONE_PID_ALIVE`;
//!   * kill one replica out-of-band (`OP_KILL`), reconcile detects the dead
//!     replica (alive -> false) and restarts it: restarts == 1, 2 live again;
//!   * set `max_restarts = 1` and kill a replica again -> reconcile restarts it
//!     once more (restarts == 2 >= max_restarts); kill again -> the replica
//!     reaches the restart cap and is marked `unhealthy == 1` (its desired
//!     slot stays occupied, no new replica is spawned);
//!   * kill the remaining pids and `stop()` to clean up.
//! Prints `ZONEPOLICYPROBE_OK` / `ZONEPOLICYPROBE_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;

mod service;

use alloc::vec::Vec;
use easy_zone::ZoneConfig;
use easyrt as e;
use easy_svc::zone;
use easy_svc::startup;
use zone_policy::driver::{table_of, ZonedDriver, ZoneIpc};
use zone_policy::{reconcile, stop, Spawner, Workload};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn fail(what: &[u8]) -> ! {
    e::console_write(b"[zonepolicyprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nZONEPOLICYPROBE_FAIL\n");
    e::exit(1)
}

/// `ZoneIpc` over the `zoned` admin endpoint (`easy_svc::ipc::call`).
struct Ipc { ep: u64 }

impl ZoneIpc for Ipc {
    fn call(&mut self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = unsafe { easy_svc::ipc::call(self.ep, op as u64, words, &[]) };
        let r = easy_svc::session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] zone-admin-ctl.
        let admin = startup::cap_slot(2).unwrap_or(0);
        if admin == 0 { fail(b"missing zone-admin-ctl cap"); }

        // The policy crate uses Vec/String -> needs an allocator.
        easy_alloc::init_static();

        let table = table_of([ZoneConfig::core("z0").with_quota(2)]);
        let mut drv = ZonedDriver::new(Ipc { ep: admin }, table);
        if !drv.ping() { fail(b"zoned ping"); }
        // Zone 0 quota 2 (OP_SET_QUOTA, admin).
        if drv.ipc_set_quota(0, 2).is_err() { fail(b"set quota 2"); }

        // 1) desired 2: reconcile spawns 2 replicas via zoned OP_SPAWN.
        let mut w = Workload::new("timerd", &["timerd"], 2).with_max_restarts(1);
        let tbl = table_of([ZoneConfig::core("z0").with_quota(2)]);
        let live = reconcile(&mut w, &tbl, &mut drv);
        if live != 2 || w.replicas.len() != 2 { fail(b"initial 2 replicas"); }
        e::console_write(b"[zonepolicyprobe] 2 replicas spawned via zoned\n");
        // both alive per OP_ZONE_PID_ALIVE
        for r in &w.replicas {
            if !drv.alive(r.id) { fail(b"replica not alive after spawn"); }
        }

        // 2) kill one out-of-band: reconcile reaps + restarts it (restarts=1).
        let victim = w.replicas[0].id;
        drv.kill_raw(0, zone_policy::driver::replica_pid(victim));
        let live = reconcile(&mut w, &tbl, &mut drv);
        if live != 2 { fail(b"heal to 2 replicas"); }
        if w.restarts() != 1 { fail(b"restarts==1 after heal"); }
        e::console_write(b"[zonepolicyprobe] heal restarts=1 live=2\n");

        // 3) reach max_restarts=1: kill the just-restarted replica -> the
        //    restart cap is exhausted, so reconcile marks it unhealthy and
        //    keeps its desired slot occupied (no new replica spawned).
        let victim2 = w.replicas[0].id;
        drv.kill_raw(0, zone_policy::driver::replica_pid(victim2));
        let live = reconcile(&mut w, &tbl, &mut drv);
        if w.unhealthy != 1 { fail(b"unhealthy==1 at max_restarts"); }
        if live != 1 { fail(b"unhealthy slot not replaced"); }
        e::console_write(b"[zonepolicyprobe] unhealthy=");
        put_num(w.unhealthy as u64);
        e::console_write(b" live=");
        put_num(live as u64);
        e::console_write(b" restarts=");
        put_num(w.restarts() as u64);
        e::console_write(b"\n");

        // 4) clean up: stop() + kill the rest.
        stop(&mut w, &mut drv);
        for i in 0..w.replicas.len() {
            let id = w.replicas[i].id;
            if id != 0 { drv.kill(id); }
        }
        e::console_write(b"[zonepolicyprobe] reconcile/self-heal ok\n");
        e::console_write(b"ZONEPOLICYPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zonepolicyprobe] panic\nZONEPOLICYPROBE_FAIL\n");
    e::exit(127)
}
