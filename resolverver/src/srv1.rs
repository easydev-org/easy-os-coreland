//! resolverver_srv1 — the "buggy" first instance. It RECEIVES one request (so the
//! caller is bound and will get CALL_PEER_DIED when we die), then crashes on
//! purpose (a null write). The supervisor detects the fault and respawns srv2.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x71D1); e::exit(1) } };
    e::log(0x71D0); // SRV1_UP
    let _ = e::recv(req);       // bind the caller (so it observes our death)
    e::log(0x71D2); // SRV1_CRASHING
    // SAFETY: deliberately faulting to simulate a crashing service.
    unsafe { core::ptr::write_volatile(core::ptr::null_mut::<u8>(), 0xAA); }
    e::exit(1)
}
