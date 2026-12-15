//! livever_srv — receives ONE Call, signals the launcher that it owes a reply, then
//! wedges forever. The launcher kills it mid-call to prove the caller gets
//! CALL_PEER_DIED instead of blocking forever.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // The request endpoint is the caller-granted Endpoint cap #0.
    let req = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x63B1); e::exit(1) } };
    // The launcher grants us a Notification cap so we can signal "I owe a reply".
    let notif = match e::find_cap_nth(e::CAP_NOTIFICATION, 0) { Some(s) => s, None => { e::log(0x63B5); e::exit(1) } };
    let _ = e::recv(req);      // take the Call, installing the one-shot reply binding
    e::notify_bits(notif, 1);  // tell launcher: I now owe a reply
    e::log(0x6395);            // SRV_RECEIVED
    loop { e::sleep(1000); }   // wedge forever (never reply)
}
