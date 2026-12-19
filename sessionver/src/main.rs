//! sessionver — per-client Session framework test root task.
//!
//! Boots sessionver_srv + TWO sessionver_cli processes concurrently. Both open
//! their OWN session against the same server and run inc/dec/get; each must see
//! only its OWN counter (1,2,3,2,2). If sessions were not isolated (shared state),
//! the interleaved counters would not match. Success: SESSION_OK (0x6340).
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const SRV: &[u8] = include_bytes!("srv.elf");
const CLI: &[u8] = include_bytes!("cli.elf");

fn main() -> ! {
    e::log(0x6350); // LAUNCH
    // One OPEN endpoint the clients send OPEN to and the server receives on.
    let open_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6351); e::exit(1) }
    };
    let srv = match e::spawn_suspended(SRV) { Some(t) => t, None => { e::log(0x6352); e::exit(1) } };
    let _ = e::cap_mint_at(open_slot, srv, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV | e::CAP_GRANT, 0);
    let _ = e::start_task(srv);

    let a = match e::spawn_suspended(CLI) { Some(t) => t, None => { e::log(0x6353); e::exit(1) } };
    let b = match e::spawn_suspended(CLI) { Some(t) => t, None => { e::log(0x6354); e::exit(1) } };
    // Both clients get SEND (+GRANT so they can pass their own reply ep) on the OPEN ep.
    let _ = e::cap_mint_at(open_slot, a, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
    let _ = e::cap_mint_at(open_slot, b, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
    let _ = e::start_task(a);
    let _ = e::start_task(b);

    let ca = e::wait(a) as i64;
    let cb = e::wait(b) as i64;
    if ca == 0 && cb == 0 { e::log(0x6340); e::exit(0) } else { e::log(0x634F | ((ca as u64 & 0xf)<<16) | ((cb as u64 & 0xf)<<20)); e::exit(1) }
}

e::easy_entry!(main);
