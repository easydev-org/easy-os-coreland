//! sessionver_srv — per-client Session framework demo (server).
//!
//! Uses libeasyrt's Genode-style SessionTable: clients OPEN a session (handing the
//! server a private reply-endpoint cap); the server mints a per-client endpoint,
//! hands it back, and thereafter each client talks on its OWN endpoint. Each
//! session keeps a private counter (state) — clients increment/decrement theirs;
//! the server answers with the per-session value, proving the sessions are
//! isolated (client A's increments never leak into client B's counter).
//!
//! Ops (per session):
//!   1 = inc   -> reply new per-session counter
//!   2 = dec   -> reply new per-session counter
//!   3 = get   -> reply current per-session counter
#![no_std]
#![no_main]
use libeasyrt as e;

const OPEN_EP: u64 = 186;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6301); // SESSION_SRV_UP
    // Clients open on this endpoint (granted by the launcher as an Endpoint cap).
    let open_ep = match e::find_endpoint_nth(0) { Some(x) => x, None => { let _ = OPEN_EP; e::log(0x63B0); e::exit(1) } };

    let mut table = e::SessionTable::new(open_ep);
    loop {
        // Accept any new session open.
        while table.accept().is_some() {}
        // Serve one pending session request (non-blocking round-robin).
        let served = table.poll(|sess, op, _arg| {
            match op {
                1 => { sess.state += 1; Some(sess.state) }
                2 => { sess.state = sess.state.saturating_sub(1); Some(sess.state) }
                3 => Some(sess.state),
                _ => Some(0),
            }
        });
        if served.is_none() {
            // Nothing to do this pass; yield so clients/other tasks run.
            e::sleep(1);
        }
    }
}
