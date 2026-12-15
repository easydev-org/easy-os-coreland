//! resolverver_srv2 — the healthy (restarted) instance. Receives one request and
//! replies 0x600D, proving the service came back after the crash.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x71F1); e::exit(1) } };
    e::log(0x71F0); // SRV2_UP
    let _ = e::recv(req);
    let _ = e::reply(0x600D);
    e::log(0x71D4); // SRV2_SERVED
    loop { e::sleep(1000); }
}
