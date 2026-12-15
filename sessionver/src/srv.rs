//! sessionver_srv — per-client Session framework demo (server) using the SDK's
//! blessed `serve_session` entrypoint.
//!
//! Each client that OPENs gets its own endpoint + `slot.state` (its private
//! counter). inc/dec/get operate on the per-session counter, proving isolation.
#![no_std]
#![no_main]
use libeasyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6301); // SESSION_SRV_UP
    let open_ep = match e::find_endpoint_nth(0) { Some(x) => x, None => { e::log(0x63B0); e::exit(1) } };
    // One call: accept per-client sessions, serve each on its own endpoint, with
    // per-session counter in slot.state.
    e::serve_session(open_ep, |_idx, sess, op, _arg, _buf| {
        match op {
            1 => { sess.state += 1; Some(sess.state) }        // inc
            2 => { sess.state = sess.state.saturating_sub(1); Some(sess.state) } // dec
            3 => Some(sess.state),                            // get
            _ => Some(0),
        }
    })
}
