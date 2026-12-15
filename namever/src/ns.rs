//! nameserver — a NAMED SERVICE REGISTRY (Fuchsia NameLookup / Genode routing).
//!
//! Providers REGISTER a name -> an endpoint capability they own; clients RESOLVE a
//! name to receive a capability to that endpoint. The generic service-discovery
//! layer: request a peer BY NAME instead of static per-peer endpoint wiring.
//!
//! Wire (cap-broker; the reply carries a CAPABILITY like Genode ROM/Session):
//!   word0 = (name bytes, up to 6, in bits 16..63) | (op in bits 0..15)
//!   REGISTER: send_cap(ns_ep, word0=NS_REGISTER|name<<16, <endpoint cap>)
//!   RESOLVE : send_cap(ns_ep, word0=NS_RESOLVE |name<<16, <client reply ep cap>)
//!             server: send_cap(client_reply_ep, NS_OK|NS_ERR, stored_cap)
#![no_std]
#![no_main]
use easyrt as e;

const NS_REGISTER: u64 = 0x7201;
const NS_RESOLVE: u64  = 0x7202;
const NS_OK: u64 = 1;
const NS_ERR: u64 = 0;
const MAX_NAMES: usize = 16;

#[derive(Clone, Copy)]
struct Entry { used: bool, name: u64, cap: usize }
const EMPTY: Entry = Entry { used: false, name: 0, cap: usize::MAX };

#[inline] fn name_of(word0: u64) -> u64 { word0 >> 16 }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6301); // NAMESERVER_UP
    let ns_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x63B0); e::exit(1) } };
    let mut table = [EMPTY; MAX_NAMES];
    loop {
        let w = e::recv(ns_ep);
        let op = w & 0xffff;
        let name = name_of(w);
        let cap_slot = e::last_cap_slot();
        if cap_slot < 0 { continue; }
        match op {
            NS_REGISTER => {
                let mut idx: Option<usize> = None;
                for i in 0..MAX_NAMES {
                    if table[i].used && table[i].name == name { idx = Some(i); break; }
                }
                if idx.is_none() { for i in 0..MAX_NAMES { if !table[i].used { idx = Some(i); break; } } }
                if let Some(i) = idx {
                    table[i] = Entry { used: true, name, cap: cap_slot as usize };
                    e::log(0x6310 | ((i as u64) << 16));
                }
            }
            NS_RESOLVE => {
                let reply_ep = e::cap_objid(cap_slot as usize).unwrap_or(0);
                let mut found: Option<usize> = None;
                for i in 0..MAX_NAMES { if table[i].used && table[i].name == name { found = Some(i); break; } }
                match found {
                    Some(i) => {
                        e::log(0x6320 | ((i as u64) << 16));
                        if reply_ep != 0 { e::send_cap(reply_ep, NS_OK, table[i].cap); }
                    }
                    None => {
                        e::log(0x6321);
                        if reply_ep != 0 { e::send_cap(reply_ep, NS_ERR, usize::MAX); }
                    }
                }
            }
            _ => {}
        }
    }
}
