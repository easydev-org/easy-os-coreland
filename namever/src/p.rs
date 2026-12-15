//! namever_p — provider: publishes an "echo" endpoint in the registry, then serves
//! echo requests on it until stopped. Name lives in word0 bits 16..63.
#![no_std]
#![no_main]
use easyrt as e;

const NS_REGISTER: u64 = 0x7201;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6360); // PROVIDER_UP
    let ns_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x6361); e::exit(1) } };
    let echo_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6362); e::exit(1) }
    };
    let echo_ep = match e::cap_objid(echo_slot) { Some(x) => x, None => { e::log(0x6363); e::exit(1) } };
    // name "echo" little-endian into bits 16..: 0x6f686365 ("echo" LE)
    let name: u64 = u64::from_le_bytes(*b"echo\0\0\0\0");
    e::send_cap(ns_ep, NS_REGISTER | (name << 16), echo_slot);
    e::log(0x6364);
    // Serve echo on our endpoint until sentinel 0.
    loop {
        let w = e::recv(echo_ep);
        if w == 0 { e::exit(0); }
        e::reply(w + 1);
    }
}
