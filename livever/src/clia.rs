//! livever_clia — Calls a server the launcher will kill mid-call. The Call must
//! return with CALL_PEER_DIED (the kernel wakes us when the server dies), not block
//! forever. Success = CLA_PEER_DIED_OK (0x6391).
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x63A1); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s,
        None => { e::log(0x63A2); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x63A3); e::exit(1) } };
    e::log(0x6396);            // CLA_CALLING
    let _ = e::call(req, rep, 7); // blocks until reply OR peer death
    let st = e::call_status();
    if st == e::CALL_PEER_DIED {
        e::log(0x6391);        // CLA_PEER_DIED_OK
        e::exit(0)
    } else {
        e::log(0x63AF | ((st as u64) << 16));
        e::exit(1)
    }
}
