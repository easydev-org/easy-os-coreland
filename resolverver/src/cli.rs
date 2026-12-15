//! resolverver_cli — calls the (initially crashy) service; first call must yield
//! CALL_PEER_DIED (the service crashed mid-call). Then it keeps retrying with a
//! deadline; once the supervisor has restarted the service, a retry returns the
//! service's reply 0x600D. Success = exit 0 after observing BOTH a PEER_DIED and a
//! subsequent successful reply.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x71E1); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71E2); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x71E3); e::exit(1) } };

    let mut saw_peer_died = false;
    let mut saw_ok = false;
    let mut tries = 0u64;
    while tries < 2000 {
        // Short per-call deadline so a retry against a not-yet-restarted endpoint
        // can't hang; a real reply returns Ok immediately.
        match e::call_checked(req, rep, 7, 20) {
            Ok(v) if v == 0x600D => { saw_ok = true; break; }
            Ok(_) => {}
            Err(e::CALL_PEER_DIED) => { saw_peer_died = true; e::log(0x71E4); }
            Err(e::CALL_TIMEOUT) => {}
            Err(_) => {}
        }
        tries += 1;
        e::sleep(2);
    }
    if saw_peer_died && saw_ok {
        e::log(0x71E0); // CLI_OK
        e::exit(0)
    } else {
        e::log(0x71EF | ((saw_peer_died as u64) << 16) | ((saw_ok as u64) << 17));
        e::exit(1)
    }
}
