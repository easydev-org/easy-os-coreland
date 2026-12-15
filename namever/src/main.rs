//! namever — named-service-registry test (root task). Boots nameserver + provider +
//! resolver. Provider publishes "echo"; resolver resolves it BY NAME, gets a
//! capability, calls it. Success = NAME_OK (0x6340): pure service discovery.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const NS: &[u8] = include_bytes!("ns.elf");
const PROV: &[u8] = include_bytes!("prov.elf");
const RES: &[u8] = include_bytes!("res.elf");

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6350);
    let ns_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6351); e::exit(1) }
    };
    let ns = match e::spawn(NS) { Some(t) => t, None => { e::log(0x6352); e::exit(1) } };
    let _ = e::cap_copy_named(ns_slot, ns, e::CAP_RECV | e::CAP_GRANT, manifest::endpoint::REQ);
    let prov = match e::spawn(PROV) { Some(t) => t, None => { e::log(0x6353); e::exit(1) } };
    let _ = e::cap_copy_named(ns_slot, prov, e::CAP_SEND | e::CAP_GRANT, manifest::endpoint::REQ);
    let res = match e::spawn(RES) { Some(t) => t, None => { e::log(0x6354); e::exit(1) } };
    let _ = e::cap_copy_named(ns_slot, res, e::CAP_SEND | e::CAP_GRANT, manifest::endpoint::REQ);

    let cp = e::wait(prov) as i64;
    let cr = e::wait(res) as i64;
    if cp == 0 && cr == 0 { e::log(0x6340); e::exit(0) } else { e::log(0x634F | ((cp as u64 & 0xf)<<16) | ((cr as u64 & 0xf)<<20)); e::exit(1) }
}
