//! idlver — dedicated IDL transport verification root task. Spawns the calc
//! server + client (whose interface is generated from idl/calc.idl), grants
//! them two Endpoint OBJECTS by capability order (no numeric endpoint ids), and
//! waits for the client. The client exercises every generated method, INCLUDING
//! the modernised `buffer` param (count_bytes) which now travels over a shared
//! dataspace (zero-copy) rather than inline words. Logs CALC_IDL_OK (0x6340) on
//! success, CALC_IDL_BAD (0x63B0) otherwise.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

const SRV: &[u8] = include_bytes!("calcserver.elf");
const CLI: &[u8] = include_bytes!("calcclient.elf");

const OK: u64 = 0x6340;
const BAD: u64 = 0x63B0;

fn main() -> ! {
    e::log(0x6301); // IDLVER_UP
    // Two Endpoint OBJECTS (request + reply). No numeric ids anywhere.
    let req = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x63E1); e::exit(1) }
    };
    let rep = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x63E2); e::exit(1) }
    };

    let srv = match e::spawn_suspended(SRV) { Some(t) => t, None => { e::log(0x63E3); e::exit(1) } };
    // Server: EP#0 request (RECV), EP#1 reply (SEND) — in this order.
    let _ = e::cap_mint_at(req, srv, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV, 0);
    let _ = e::cap_mint_at(rep, srv, e::named_slot(manifest::endpoint::REP), e::CAP_SEND, 0);
    let _ = e::start_task(srv);

    let cli = match e::spawn_suspended(CLI) { Some(t) => t, None => { e::log(0x63E4); e::exit(1) } };
    // Client: EP#0 request (SEND), EP#1 reply (RECV) — same order.
    let _ = e::cap_mint_at(req, cli, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND, 0);
    let _ = e::cap_mint_at(rep, cli, e::named_slot(manifest::endpoint::REP), e::CAP_RECV, 0);
    let _ = e::start_task(cli);

    // Wait for the client to finish; its exit code is 0 iff every assertion held.
    let code = e::wait(cli);
    if code == 0 {
        e::log(OK);
        e::exit(0)
    } else {
        e::log(BAD);
        e::exit(1)
    }
}

e::easy_entry!(main);
