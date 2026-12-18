//! substarter — asks its zone manager to create a subzone (OP_SUBZONE on the
//! zone-admin-ctl endpoint, granted because the fragment declares subzone-admin).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;

const OP_SUBZONE: u64 = 1014;
const UP: u64 = 0x64B0;

fn main() -> ! {
    e::log(UP);
    let adm = match e::endpoint_named(b"zone-admin-ctl") {
        Some(x) => x,
        None => { e::log(UP | 1); e::exit(1) }
    };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(UP | 2); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(UP | 3); e::exit(1) } };
    let tid = e::call(adm, rep, OP_SUBZONE);
    e::log(UP | ((if tid != u64::MAX { 1u64 } else { 0 }) << 16));
    e::exit(0)
}

e::easy_entry!(main);
