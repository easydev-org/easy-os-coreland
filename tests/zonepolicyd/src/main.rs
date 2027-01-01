//! zonepolicyd — resident zone-policy reconcile daemon (easy-os-zone
//! `zone-policy` driving coreland `zoned` at runtime).
//!
//! Unlike `zonepolicyprobe` (a one-shot self-test), this is a long-lived
//! service that owns a set of workloads and keeps them reconciled:
//!   * startup: reads `ZONEPOLICY=<workload>` from the startup env, e.g.
//!     `name=timerd;zone=0;desired=2;max_restarts=1;quota=2` (one workload);
//!     declares the zone table, sets the zone quota via `zoned OP_SET_QUOTA`,
//!     and reconciles immediately (spawns `desired` replicas through
//!     `zoned OP_SPAWN`, liveness via `OP_ZONE_PID_ALIVE`).
//!   * main loop: non-blocking IPC receive + periodic reconcile every
//!     `RECONCILE_MS` (100 ms): dead replicas are reaped and restarted
//!     (`restarts += 1`) up to `max_restarts`, after which the replica is
//!     marked `unhealthy` and keeps its desired slot (no replacement).
//!   * IPC ops (on the service endpoint):
//!       `OP_STATUS`  (0x100) -> packed status: running | desired<<16 |
//!                               restarts<<32 | generation<<48
//!       `OP_UNHEALTHY` (0x101) -> unhealthy count
//!       `OP_RECONCILE` (0x102) -> force a reconcile, returns live count
//!       `OP_PING` (0x103) -> 0x5a4f4e45
//!   * cleanup on exit (never reached unless killed): `stop()`.
//!
//! Prints `ZONEPOLICYD_OK` after the first reconcile (so QEMU regressions can
//! wait for it) and logs state changes.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

extern crate alloc;

mod service;

use easy_zone::ZoneConfig;
use easyrt as e;
use easy_svc::session::Reply;
use easy_svc::{ipc, startup};
use zone_policy::driver::{table_of, ZonedDriver, ZoneIpc};
use zone_policy::{pack_status, reconcile, stop, Spawner, Workload};

const OP_STATUS: u32 = 0x100;
const OP_UNHEALTHY: u32 = 0x101;
const OP_RECONCILE: u32 = 0x102;
const OP_PING: u32 = 0x103;
const PING_MAGIC: u64 = 0x5a4f_4e45;
const RECONCILE_MS: u64 = 100;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn log(k: &[u8], v: u64) {
    e::console_write(b"[zonepolicyd] ");
    e::console_write(k);
    e::console_write(b"=");
    put_num(v);
    e::console_write(b"\n");
}

/// `ZoneIpc` over the `zoned` admin endpoint (`easy_svc::ipc::call`).
struct Ipc { ep: u64 }
impl ZoneIpc for Ipc {
    fn call(&mut self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = unsafe { ipc::call(self.ep, op as u64, words, &[]) };
        let r = Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }
}

/// Parse `ZONEPOLICY=` startup env: `name=<svc>;zone=<n>;desired=<n>;max_restarts=<n>;quota=<n>`.
struct Plan { name: [u8; 32], name_len: usize, zone: u8, desired: u32, max_restarts: u32, quota: u32 }
fn parse_plan(buf: &[u8]) -> Plan {
    let mut p = Plan { name: [0; 32], name_len: 0, zone: 0, desired: 1, max_restarts: 1, quota: 0 };
    for field in buf.split(|&c| c == b';') {
        let Some(eq) = field.iter().position(|&c| c == b'=') else { continue };
        let (k, v) = (&field[..eq], &field[eq + 1..]);
        let dec = |v: &[u8]| { let mut n = 0u64; for &c in v { if c.is_ascii_digit() { n = n * 10 + (c - b'0') as u64; } } n };
        match k {
            b"name" => { let l = v.len().min(p.name.len()); p.name[..l].copy_from_slice(&v[..l]); p.name_len = l; }
            b"zone" => p.zone = dec(v) as u8,
            b"desired" => p.desired = dec(v) as u32,
            b"max_restarts" => p.max_restarts = dec(v) as u32,
            b"quota" => p.quota = dec(v) as u32,
            _ => {}
        }
    }
    p
}

/// Read the `ZONEPOLICY=` entry from the startup env (via easy_svc::startup).
fn startup_plan() -> Option<Plan> {
    // startup::env returns the i-th env string; scan up to 16.
    let mut i = 0usize;
    loop {
        let mut buf = [0u8; 128];
        let n = unsafe { startup::env(i, &mut buf) };
        if n == 0 { return None; }
        if let Some(rest) = buf[..n].strip_prefix(b"ZONEPOLICY=") {
            return Some(parse_plan(rest));
        }
        i += 1;
        if i >= 16 { return None; }
    }
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        let admin = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || rep == 0 || admin == 0 {
            e::console_write(b"[zonepolicyd] missing caps\n");
            e::exit(1);
        }
        easy_alloc::init_static();
        let plan = match startup_plan() {
            Some(p) => p,
            None => {
                e::console_write(b"[zonepolicyd] no ZONEPOLICY env\n");
                e::exit(1);
            }
        };
        let name = core::str::from_utf8(&plan.name[..plan.name_len]).unwrap_or("timerd");
        let table = table_of([ZoneConfig::core("z0").with_quota(plan.quota)]);
        let mut drv = ZonedDriver::new(Ipc { ep: admin }, table);
        if !drv.ping() {
            e::console_write(b"[zonepolicyd] zoned ping failed\n");
            e::exit(1);
        }
        if plan.quota != 0 { let _ = drv.ipc_set_quota(plan.zone, plan.quota); }
        let tbl = table_of([ZoneConfig::core("z0").with_quota(plan.quota)]);
        let mut w = Workload::new(name, &[name], plan.desired).with_max_restarts(plan.max_restarts);
        let live = reconcile(&mut w, &tbl, &mut drv);
        log(b"live", live as u64);
        log(b"unhealthy", w.unhealthy as u64);
        e::console_write(b"ZONEPOLICYD_OK\n");

        // Main loop: non-blocking IPC + periodic reconcile.
        ipc::set_recv_slot(e::SELF_CNODE, ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
        let mut last = e::clock::now_ns();
        loop {
            let now = e::clock::now_ns();
            if now.saturating_sub(last) >= RECONCILE_MS * 1_000_000 {
                last = now;
                let before = w.unhealthy;
                let live = reconcile(&mut w, &tbl, &mut drv);
                if w.unhealthy != before {
                    log(b"unhealthy", w.unhealthy as u64);
                }
                let _ = live;
            }
            if let Some(m) = ipc::nb_recv(ep, rep) {
                let op = m.label() as u32;
                let r: Result<u64, u32> = match op {
                    OP_PING => Ok(PING_MAGIC),
                    OP_STATUS => Ok(pack_status(&w)),
                    OP_UNHEALTHY => Ok(w.unhealthy as u64),
                    OP_RECONCILE => Ok(reconcile(&mut w, &tbl, &mut drv) as u64),
                    _ => Err(easy_svc::errno::ENOSYS),
                };
                ipc::reply(rep, 0, &[easy_svc::session::reply_result(r).word()]);
            } else {
                e::yield_now();
            }
        }
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[zonepolicyd] panic\n");
    e::exit(127)
}
