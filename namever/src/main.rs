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

fn main() -> ! {
    e::log(0x6350);
    let ns_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x6351); e::exit(1) }
    };
    // Spawn each child SUSPENDED, grant it the ns endpoint BY NAME (req), then
    // start it — the race-free resource-manager pattern (works on both worlds).
    let ns = match e::spawn_suspended(NS) { Some(t) => t, None => { e::log(0x6352); e::exit(1) } };
    let _ = e::cap_mint_at(ns_slot, ns, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV | e::CAP_GRANT, 0);
    let _ = e::start_task(ns);
    let prov = match e::spawn_suspended(PROV) { Some(t) => t, None => { e::log(0x6353); e::exit(1) } };
    let _ = e::cap_mint_at(ns_slot, prov, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
    let _ = e::start_task(prov);
    let res = match e::spawn_suspended(RES) { Some(t) => t, None => { e::log(0x6354); e::exit(1) } };
    let _ = e::cap_mint_at(ns_slot, res, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
    let _ = e::start_task(res);

    let cp = e::wait(prov) as i64;
    let cr = e::wait(res) as i64;
    if cp == 0 && cr == 0 { e::log(0x6340); e::exit(0) } else { e::log(0x634F | ((cp as u64 & 0xf)<<16) | ((cr as u64 & 0xf)<<20)); e::exit(1) }
}

e::easy_entry!(main);
