//! livever_clib — Calls an endpoint NOTHING serves, with a short deadline. The Call
//! must return CALL_TIMEOUT (a wedged/absent server must not block forever).
//! Success = CLB_TIMEOUT_OK (0x6392).
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x63B2); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s,
        None => { e::log(0x63B3); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x63B4); e::exit(1) } };
    // 20 ticks (~0.2 s at 100 Hz); nothing will ever reply.
    match e::call_checked(req, rep, 9, 20) {
        Err(e::CALL_TIMEOUT) => { e::log(0x6392); e::exit(0) }
        Err(s) => { e::log(0x63BF | ((s as u64) << 16)); e::exit(1) }
        Ok(v)  => { e::log(0x63BE | ((v & 0xffff) << 16)); e::exit(1) }
    }
}
