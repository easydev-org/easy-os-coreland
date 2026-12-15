//! namever_r — resolver: looks up "echo" in the registry BY NAME, receives a
//! capability to the provider's endpoint (never told its id), sends a word, checks
//! the echo, then stops the provider. Success logs RESOLVER_OK.
#![no_std]
#![no_main]
use easyrt as e;

const NS_RESOLVE: u64 = 0x7202;
const NS_OK: u64 = 1;
const NS_ERR: u64 = 0;

fn main() -> ! {
    e::log(0x6370); // RESOLVER_UP
    let ns_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x6371); e::exit(1) } };
    // Private reply endpoint for the RESOLVE handshake.
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6372); e::exit(1) }
    };
    let rep_ep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x6373); e::exit(1) } };
    let name: u64 = u64::from_le_bytes(*b"echo\0\0\0\0");
    // Ask the registry to send us a cap to "echo" on our reply ep. The provider
    // may not have REGISTERed yet (independent child start order), so retry a
    // bounded number of times until the name resolves — a name registry client
    // waits for its provider instead of racing it.
    let mut tag = NS_ERR;
    let mut tries = 0u32;
    while tries < 2000 {
        e::send_cap(ns_ep, NS_RESOLVE | (name << 16), rep_slot);
        tag = e::recv(rep_ep);
        if tag == NS_OK { break; }
        tries += 1;
        e::sleep(2);
    }
    if tag != NS_OK { e::log(0x6374); e::exit(1); }
    let echo_cap = e::last_cap_slot();
    if echo_cap < 0 { e::log(0x6375); e::exit(1); }
    // Use the resolved capability — we never knew the provider's endpoint id.
    let got = e::call(e::cap_objid(echo_cap as usize).unwrap_or(0), rep_ep, 41);
    if got == 42 {
        e::log(0x6376);
        // stop the provider: send sentinel 0 to its endpoint
        e::send(e::cap_objid(echo_cap as usize).unwrap_or(0), 0);
        e::exit(0)
    } else {
        e::log(0x6377 | ((got & 0xffff) << 16));
        e::exit(1)
    }
}

e::easy_entry!(main);
