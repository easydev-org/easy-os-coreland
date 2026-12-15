//! sessionver_cli — per-client Session framework demo (client).
//!
//! Opens its OWN session against the server, then runs a sequence of inc/dec/get
//! RPCs on its private session endpoint and checks the values. Two of these run
//! concurrently against the same server; each sees only its OWN session state.
//!
//! The client mints its own reply endpoint, hands it to the server during OPEN,
//! and receives a per-client session endpoint back. All subsequent RPCs go to
//! that private endpoint (Genode Session_capability model).
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // The server's OPEN endpoint is the launcher-granted Endpoint cap #0.
    let open_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x6311); e::exit(1) } };

    // Mint our private reply endpoint (RECV here); the server will send the
    // session endpoint cap back on it.
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6312); e::exit(1) }
    };
    let rep_ep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x6313); e::exit(1) } };

    let sess = match e::ClientSession::open(open_ep, rep_ep) {
        Some(s) => s, None => { e::log(0x6314); e::exit(1) }
    };
    e::log(0x6320 | ((sess.id & 0xffff) << 16));

    // Per-session semantics: start at 0; inc 3 times -> 3; dec -> 2; get -> 2.
    let v1 = sess.rpc(1, 0); // inc -> 1
    let v2 = sess.rpc(1, 0); // inc -> 2
    let v3 = sess.rpc(1, 0); // inc -> 3
    let v4 = sess.rpc(2, 0); // dec -> 2
    let v5 = sess.rpc(3, 0); // get -> 2

    let ok = v1 == 1 && v2 == 2 && v3 == 3 && v4 == 2 && v5 == 2;
    if ok { e::log(0x6330); e::exit(0) } else { e::log(0x633F | (v5 << 16)); e::exit(1) }
}
