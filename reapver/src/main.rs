//! reapver — crashed-client session reaping test (definitive form).
//!
//! MAX_SESSIONS is 16. We spawn 20 clients that EACH open a session, do one RPC,
//! and then die WITHOUT sending CLOSE (a crash). If the server did NOT reap dead
//! clients, the first 16 would leak their slots and client #17..20 (and the final
//! checker) could never open — the table would be permanently exhausted.
//!
//! The server is the stock `serve_server_session`, whose `accept()` calls
//! `reap_dead()` every pass, so a crashed client's slot is reclaimed and the table
//! never fills. The FINAL checker client must still be served.
//! Success = REAP_PASS (0x71A9): >16 sequential crash-then-open cycles all served.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const SRV: &[u8] = include_bytes!("srv.elf");
const CLI: &[u8] = include_bytes!("cli.elf");

// 20 > MAX_SESSIONS (16): without reaping, opens #17+ would fail.
const N: usize = 20;

fn main() -> ! {
    e::log(0x71C0); // LAUNCH
    let open_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71C1); e::exit(1) }
    };
    let srv = match e::spawn_suspended(SRV) { Some(t) => t, None => { e::log(0x71C3); e::exit(1) } };
    let _ = e::cap_mint_at(open_slot, srv, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV | e::CAP_GRANT, 0);
    let _ = e::start_task(srv);

    // 20 crash-cycles: each client opens, RPCs, then dies without CLOSE. Run them
    // STRICTLY SEQUENTIALLY (spawn, grant, wait) so each death is visible before the
    // next open — this forces the server through >MAX_SESSIONS open/close cycles.
    let mut failed = 0u64;
    let mut i = 0usize;
    while i < N {
        let c = match e::spawn_suspended(CLI) { Some(t) => t, None => { e::log(0x71C4); e::exit(1) } };
        let _ = e::cap_mint_at(open_slot, c, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
        let _ = e::start_task(c);
        let code = e::wait(c) as i64;
        if code != 0 { failed += 1; }
        e::log(0x71C5 | ((i as u64 & 0xffff) << 16) | ((code as u64 & 0xf) << 32));
        i += 1;
    }

    e::log(0x71A0 | ((failed & 0xffff) << 16)); // REAPED cycles: failed=<n>
    if failed == 0 { e::log(0x71A9); e::exit(0) } else { e::log(0x71AF | ((failed & 0xf) << 16)); e::exit(1) }
}

e::easy_entry!(main);
