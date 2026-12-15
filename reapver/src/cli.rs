//! reapver_cli — opens a session, issues ONE RPC (must be served: value >= 1), then
//! exits WITHOUT sending CLOSE (simulating a crash that leaks its session slot
//! unless the server reaps it). Success = exit 0.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let open_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x71D1); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71D2); e::exit(1) }
    };
    let rep_ep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x71D3); e::exit(1) } };
    let sess = match e::ClientSession::open(open_ep, rep_ep) { Some(s) => s, None => { e::log(0x71D4); e::exit(1) } };
    let v = sess.rpc(1, 0); // increment -> served value >= 1
    if v >= 1 { e::exit(0) } else { e::log(0x71DF | ((v & 0xffff) << 16)); e::exit(1) }
}
