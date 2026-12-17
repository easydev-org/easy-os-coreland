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
    // Subzone: ask our manager (via the admin endpoint, granted only because this
    // service declares subzone-admin in the zone fragment) to spawn a child
    // zone-manager (its own fragment region + fs-open).
    let sub = match e::endpoint_named(b"zone-admin-ctl") {
        Some(a) => call(a, rep, OP_SUBZONE, 0),
        None => u64::MAX,
    };
    e::log(0x63B1 | ((sub & 0xffff) << 16));
    // The subzone manager starts its own service asynchronously; wait until it
    // logs its CFG_OK marker (0x6394) so the test observes a live subzone.
    let mut wt = 0u64;
    while !e::task_alive(sub as usize) && wt < 50 { e::sleep(10); wt += 1; }
    e::sleep(100);
    if n1 == n0 + 1 && k == 1 && n2 == n0 && denied_ok && sub != u64::MAX {
        e::log(0x63B0); // ZONE_DYN_OK
        e::exit(0)
    } else {
        e::log(0x63BF);
        e::exit(1)
    }
}

e::easy_entry!(main);
