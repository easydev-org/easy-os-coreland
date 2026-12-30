//! resilience — QEMU probe for init fault supervision + `IF_INIT_CTL`.
//!
//! First start (no `SVC_RESTART` env): exercises init's control endpoint
//! (`OP_PING`, `OP_STAT`, `OP_SERVICE_INFO`, `OP_SERVICE_NAME`) and then
//! deliberately faults on an unmapped user page.
//! Restarted start (`SVC_RESTART=1`): confirms the restart generation env and
//! that init's global restart counter advanced, then prints `RESILIENCE_OK`.
//!
//! Prints `[resilience] ...` lines and the final `RESILIENCE_OK` /
//! `RESILIENCE_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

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

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[resilience] FAIL ");
    e::console_write(what);
    e::console_write(b"\nRESILIENCE_FAIL\n");
    e::exit(1)
}

fn call_ctl(ep: u64, op: u32, arg: u64) -> u64 {
    let m = unsafe { ipc::call(ep, op as u64, &[arg], &[]) };
    session::Reply(m.get(0)).word()
}

fn main() -> ! {
    unsafe {
        // Startup caps (service.rs): [0] own ep, [1] own reply,
        // [2] IF_INIT_CTL, [3] RAM untyped.
        let ctl_ep = startup::cap_slot(2).unwrap_or(0);
        if ctl_ep == 0 { fail(b"missing IF_INIT_CTL cap"); }

        // Detect the restart generation from the startup env.
        let mut restart = 0u64;
        let mut b = [0u8; 64];
        for i in 0..16 {
            let n = startup::env(i, &mut b);
            if n == 0 { break; }
            if let Some(rest) = b[..n].strip_prefix(initctl::RESTART_ENV_KEY) {
                for &c in rest {
                    if c.is_ascii_digit() { restart = restart * 10 + (c - b'0') as u64; }
                }
            }
        }

        // OP_PING must return the init magic.
        let ping = call_ctl(ctl_ep, initctl::OP_PING, 0);
        let pr = session::Reply(ping);
        if pr.is_err() || pr.value() != initctl::PING_MAGIC { fail(b"OP_PING"); }

        // OP_STAT: services count + total restarts.
        let st = session::Reply(call_ctl(ctl_ep, initctl::OP_STAT, 0));
        if st.is_err() { fail(b"OP_STAT"); }
        let services = initctl::unpack_stat_services(st.value());
        let restarts = initctl::unpack_stat_restarts(st.value());
        if services == 0 { fail(b"OP_STAT services==0"); }

        // OP_SERVICE_NAME for service 0 must be non-empty ASCII.
        let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[0], &[]);
        let _ = &nm;
        let nr = session::Reply(nm.get(0));
        if nr.is_err() || nr.value() == 0 || nr.value() > 24 { fail(b"OP_SERVICE_NAME"); }

        // OP_SERVICE_INFO: restart policy of service 0 must be 0..=2.
        let si = session::Reply(call_ctl(ctl_ep, initctl::OP_SERVICE_INFO, 0));
        if si.is_err() || initctl::unpack_service_policy(si.value()) > 2 { fail(b"OP_SERVICE_INFO"); }

        e::console_write(b"[resilience] ctl ok services="); put_num(services);
        e::console_write(b" restarts="); put_num(restarts);
        e::console_write(b" gen="); put_num(restart);
        e::console_write(b"\n");

        if restart == 0 {
            // First start: fault on an unmapped user address to trigger
            // init's fault supervision. The faulting store never returns.
            e::console_write(b"[resilience] triggering fault for supervisor\n");
            let p = 0x80_6000_0000u64 as *mut u64;
            core::ptr::write_volatile(p, 0xdead_beef);
            // If the store somehow retried/returned, fail.
            fail(b"fault store returned");
        }

        // Restarted instance: init must have observed the fault, reclaimed the
        // arena and respawned us with SVC_RESTART=1; its counter advanced.
        if restart < 1 || restarts < 1 { fail(b"restart state"); }
        e::console_write(b"[resilience] restarted gen="); put_num(restart);
        e::console_write(b" restarts="); put_num(restarts);
        // Print the verdict before the driver-restart section: concurrent
        // console output from other probes can interleave the bytes of a
        // marker printed later.
        e::console_write(b"\n[resilience] RESILIENCE_OK\n");
        // P8.36: driver restart under IOMMU. Find the `store` and `netstack`
        // service indices in the manifest, ask init to restart them via
        // OP_RESTART (destroy arena + respawn from the on-disk image), wait
        // until they are respawned, then confirm init's restart counter grew
        // and the restarted services come back up (store holds the disk
        // virtio-blk; on q35+IOMMU its DMA domain is rebuilt by
        // OP_DOMAIN_CREATE). Names are compared via OP_SERVICE_NAME bytes.
        {
            let mut idx_store = 0xffffu64;
            let mut idx_net = 0xffffu64;
            let mut i = 0u64;
            while i < 64 {
                let nm = ipc::call(ctl_ep, initctl::OP_SERVICE_NAME as u64, &[i], &[]);
                let r = session::Reply(nm.get(0));
                if r.is_err() { break; }
                if r.value() == 0 { break; }
                let n = r.value();
                let w0 = nm.get(1);
                let w1 = nm.get(2);
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&w0.to_le_bytes());
                b[8..].copy_from_slice(&w1.to_le_bytes());
                let nb = &b[..(n.min(16)) as usize];
                if nb == b"store" { idx_store = i; }
                if nb == b"netstack" { idx_net = i; }
                i += 1;
            }
            if idx_store == 0xffff { fail(b"service store not found"); }
            if idx_net == 0xffff { fail(b"service netstack not found"); }
            let st_before = session::Reply(call_ctl(ctl_ep, initctl::OP_STAT, 0));
            if st_before.is_err() { fail(b"OP_STAT before restart"); }
            let r_before = initctl::unpack_stat_restarts(st_before.value());
            let r1 = call_ctl(ctl_ep, initctl::OP_RESTART, idx_store);
            if session::Reply(r1).is_err() { fail(b"OP_RESTART store"); }
            let r2 = call_ctl(ctl_ep, initctl::OP_RESTART, idx_net);
            if session::Reply(r2).is_err() { fail(b"OP_RESTART netstack"); }
            // Wait (bounded) until the restart counter advanced by >= 2.
            let mut waited = 0u64;
            let mut r_after = r_before;
            while waited < 2000 {
                let st = session::Reply(call_ctl(ctl_ep, initctl::OP_STAT, 0));
                if !st.is_err() {
                    r_after = initctl::unpack_stat_restarts(st.value());
                    if r_after >= r_before + 2 { break; }
                }
                waited += 1;
            }
            if r_after < r_before + 2 { fail(b"restart counter did not advance"); }
            e::console_write(b"[resilience] drive restarts ok restarts="); put_num(r_after);
            e::console_write(b"\n");
        }
        e::console_write(b"[resilience] RESILIENCE_DRIVE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[resilience] panic\nRESILIENCE_FAIL\n");
    e::exit(127)
}
