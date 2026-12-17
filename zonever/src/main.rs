//! zonever — verifier client that lives inside a zone and exercises its manager's
//! dynamic control endpoint ("zone-ctl", forwarded by the manager to its children).
//!
//! Sequence:
//!   1. call OP_STATUS        -> n0 (declared services alive)
//!   2. call OP_SPAWN(1)      -> tid of a dynamically spawned echosrv2
//!   3. call OP_STATUS        -> n1 (n0 + 1)
//!   4. call OP_KILL(tid)     -> 1
//!   5. call OP_STATUS        -> n2 (== n0)
//! Success marker: 0x63B0 ZONE_DYN_OK (all five checks true).
#![no_std]
#![no_main]
use easyrt as e;

const OP_SPAWN: u64 = 1010;
const OP_KILL: u64 = 1011;
const OP_STATUS: u64 = 1012;
const OP_SUBZONE: u64 = 1014;
const OP_SET_QUOTA: u64 = 1015;
const OP_QUOTA: u64 = 1016;
const OP_UPDATE_FRAG: u64 = 1017;
const OP_ROLLBACK_FRAG: u64 = 1018;

fn put_u64(buf: &mut [u8], off: usize, v: u64) -> usize {
    let b = v.to_le_bytes();
    let mut i = 0; while i < 8 { buf[off + i] = b[i]; i += 1; }
    off + 8
}
fn put_bytes(buf: &mut [u8], off: usize, s: &[u8]) -> usize {
    let pad = (s.len() + 7) & !7;
    let mut i = 0; while i < s.len() { buf[off + i] = s[i]; i += 1; }
    off + pad
}

/// Build a v3 zone fragment: zonever (keeps itself, declares subzone-admin) +
/// two new sleepy services. Used for the hot fragment-update check.
fn build_updated_fragment(buf: &mut [u8]) -> usize {
    let mut o = 0usize;
    o = put_u64(buf, o, 0x4541_5359_4d46_5354); // MAGIC
    o = put_u64(buf, o, 3); // version
    o = put_u64(buf, o, 3); // 3 services
    // service 1: ver (zonever), ifaces=[subzone-admin], wants echo2
    o = put_u64(buf, o, 3); o = put_bytes(buf, o, b"ver");
    o = put_u64(buf, o, 0); // zone
    let p = b"/bin/zonever";
    o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
    o = put_u64(buf, o, 0); // need
    o = put_u64(buf, o, 0); // persist
    o = put_u64(buf, o, 1); // n_ifaces
    let inf = b"subzone-admin";
    o = put_u64(buf, o, inf.len() as u64); o = put_bytes(buf, o, inf);
    o = put_u64(buf, o, 0); // iface arg
    o = put_u64(buf, o, 0); // provides
    o = put_u64(buf, o, 1); // wants count
    o = put_u64(buf, o, 5); o = put_bytes(buf, o, b"echo2");
    o = put_u64(buf, o, u64::MAX); // PATH_MARKER
    // service 2/3: sleepy1, sleepy2 -> /bin/sleepy, persistent
    for nm in [&b"sleepy1"[..], &b"sleepy2"[..]] {
        o = put_u64(buf, o, nm.len() as u64); o = put_bytes(buf, o, nm);
        o = put_u64(buf, o, 0); // zone
        let p = b"/bin/sleepy";
        o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
        o = put_u64(buf, o, 0); // need
        o = put_u64(buf, o, 1); // persist
        o = put_u64(buf, o, 0); // n_ifaces
        o = put_u64(buf, o, 0); // provides
        o = put_u64(buf, o, 0); // wants
        o = put_u64(buf, o, u64::MAX); // PATH_MARKER
    }
    // v3 zones section: 0 zones
    o = put_u64(buf, o, 0);
    o
}

fn call(ctl: u64, rep: u64, op: u64, arg: u64) -> u64 {
    e::call(ctl, rep, op | (arg << 32))
}

fn main() -> ! {
    e::log(0x63A0); // ZONEVER_UP
    let ctl = match e::endpoint_named(b"zone-ctl") {
        Some(x) => x, None => { e::log(0x63A1); e::exit(1) }
    };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x63A2); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x63A3); e::exit(1) } };

    // Give the declared services a moment to come up before counting.
    e::sleep(100);
    let n0 = call(ctl, rep, OP_STATUS, 0);
    e::log(0x63A4 | ((n0 & 0xffff) << 16));
    let tid = call(ctl, rep, OP_SPAWN, 1);
    e::log(0x63A5 | ((tid & 0xffff) << 16));
    if tid == u64::MAX { e::exit(1); }
    e::sleep(50);
    let n1 = call(ctl, rep, OP_STATUS, 0);
    let k = call(ctl, rep, OP_KILL, tid);
    e::sleep(50);
    let n2 = call(ctl, rep, OP_STATUS, 0);
    e::log(0x63A6 | ((n1 & 0xffff) << 16));
    e::log(0x63A7 | ((k & 0xffff) << 16));
    e::log(0x63A8 | ((n2 & 0xffff) << 16));
    // Privilege check: OP_SUBZONE on the plain zone-ctl endpoint must be DENIED.
    let denied = call(ctl, rep, OP_SUBZONE, 0);
    let denied_ok = denied == u64::MAX;
    e::log(0x63B2 | ((denied_ok as u64) << 16));
    // Per-zone quota: set max dynamic services = 1, verify a 2nd dynamic spawn is
    // refused (u64::MAX), then lift the quota and verify spawn works again.
    let adm_ep = e::endpoint_named(b"zone-admin-ctl");
    let quota_ok = match adm_ep {
        Some(a) => {
            let _ = call(a, rep, OP_SET_QUOTA, 1);
            let q = call(a, rep, OP_QUOTA, 0);
            let d1 = call(ctl, rep, OP_SPAWN, 1); // 1st dynamic: allowed (quota=1)
            let d2 = call(ctl, rep, OP_SPAWN, 1); // 2nd dynamic: refused (quota hit)
            if d1 != u64::MAX { let _ = call(ctl, rep, OP_KILL, d1); }
            let _ = call(a, rep, OP_SET_QUOTA, 0); // lift quota
            let d3 = call(ctl, rep, OP_SPAWN, 1); // allowed again
            if d3 != u64::MAX { let _ = call(ctl, rep, OP_KILL, d3); }
            q == 1 && d1 != u64::MAX && d2 == u64::MAX && d3 != u64::MAX
        }
        None => false,
    };
    e::log(0x63B3 | ((quota_ok as u64) << 16));
    // Subzone: ask our manager (via the admin endpoint, granted only because this
    // service declares subzone-admin in the zone fragment) to spawn a child
    // zone-manager (its own fragment region + fs-open).
    let sub = match adm_ep {
        Some(a) => call(a, rep, OP_SUBZONE, 0),
        None => u64::MAX,
    };
    e::log(0x63B1 | ((sub & 0xffff) << 16));
    // Hot fragment update: send a new fragment via a SharedPage to the admin
    // endpoint (OP_UPDATE_FRAG). The manager replaces its active fragment and
    // converges: srva (removed) is killed, sleepy1+sleepy2 (added) are spawned.
    // Expected alive count goes from n0 to n0 + 1.
    let mut upd_ok = false;
    if let Some(a) = adm_ep {
        if let Some(pg) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
            if let Some(va) = e::map_shared(pg) {
                let dst = unsafe { e::slice_at_mut(va, 4096) };
                let hdr = put_u64(dst, 0, 0);
                let flen = build_updated_fragment(&mut dst[hdr..]);
                let _ = put_u64(dst, 0, flen as u64);
                e::send_cap(a, OP_UPDATE_FRAG, pg);
                e::sleep(150);
                let n3 = call(ctl, rep, OP_STATUS, 0);
                e::log(0x63B4 | ((n3 & 0xffff) << 16));
                // Rollback: restore the previous fragment -> back to n0.
                let _ = call(a, rep, OP_ROLLBACK_FRAG, 0);
                e::sleep(150);
                let n4 = call(ctl, rep, OP_STATUS, 0);
                e::log(0x63B6 | ((n4 & 0xffff) << 16));
                // Re-apply the updated fragment so the final state stays n0+1.
                if let Some(pg2) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                    if let Some(va2) = e::map_shared(pg2) {
                        let dst2 = unsafe { e::slice_at_mut(va2, 4096) };
                        let hdr2 = put_u64(dst2, 0, 0);
                        let flen2 = build_updated_fragment(&mut dst2[hdr2..]);
                        let _ = put_u64(dst2, 0, flen2 as u64);
                        e::send_cap(a, OP_UPDATE_FRAG, pg2);
                        e::sleep(150);
                    }
                }
                let n5 = call(ctl, rep, OP_STATUS, 0);
                e::log(0x63B7 | ((n5 & 0xffff) << 16));
                upd_ok = n3 == n0 + 1 && n4 == n0 && n5 == n0 + 1;
            }
        }
    }
    e::log(0x63B5 | ((upd_ok as u64) << 16));
    // The subzone manager starts its own service asynchronously; wait until it
    // logs its CFG_OK marker (0x6394) so the test observes a live subzone.
    let mut wt = 0u64;
    while !e::task_alive(sub as usize) && wt < 50 { e::sleep(10); wt += 1; }
    e::sleep(100);
    if n1 == n0 + 1 && k == 1 && n2 == n0 && denied_ok && quota_ok && sub != u64::MAX && upd_ok {
        e::log(0x63B0); // ZONE_DYN_OK
        e::exit(0)
    } else {
        e::log(0x63BF);
        e::exit(1)
    }
}

e::easy_entry!(main);
