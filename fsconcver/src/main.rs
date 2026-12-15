// fsconcver — MULTI-CLIENT fs concurrency verifier (parent). Runs as bootinit's
// init service (caps: SharedPage#0=ctl, EP#0=fs req, EP#1=fs rep). It spawns TWO
// independent worker PROCESSES concurrently and cap-copies the SAME fs req/rep
// endpoints + a control SharedPage to each. Both hammer the fs at the same time.
// If replies can cross between concurrent clients on the shared reply endpoint,
// a worker's self-consistency check fails. Success: FSCONC_OK (0x635A) iff BOTH
// workers exit 0.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

const WA: &[u8] = include_bytes!("fsconc_worker.elf");
const WB: &[u8] = include_bytes!("fsconc_worker.elf");

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6351); // FSCONC_UP
    let req = match e::find_endpoint_nth(manifest::endpoint::REQ){Some(x)=>x,None=>{e::log(0x6352);e::exit(1)}};
    let rep = match e::find_endpoint_nth(manifest::endpoint::REP){Some(x)=>x,None=>{e::log(0x6353);e::exit(1)}};

    // Sanity: the fs must be alive (a single read must succeed) before we race.
    {
        let mut ctl = match e::SharedPage::map(e::find_cap_nth(e::CAP_SHAREDPAGE, 0).unwrap_or(0), 4096) {
            Some(p)=>p, None=>{e::log(0x6354);e::exit(1)}
        };
        match e::fs_read_all(req, rep, &mut ctl, b"/small.txt") {
            Some(_) => e::log(0x6356),
            None => { e::log(0x6355); e::exit(1); }
        }
    }

    let mut ca = 1i64;
    let mut cb = 1i64;
    // Spawn two workers, granting each the SAME fs endpoints + its own ctl page.
    let a = e::spawn(WA);
    let b = e::spawn(WB);
    if let Some(a) = a {
        // req SEND, rep RECV, ctl SharedPage.
        if let Some(reqslot) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REQ) { let _ = e::cap_copy(reqslot, a, e::CAP_SEND | e::CAP_GRANT); }
        if let Some(repslot) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REP) { let _ = e::cap_copy(repslot, a, e::CAP_RECV | e::CAP_GRANT); }
        if let Some(pslot) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { let _ = e::cap_copy(pslot, a, e::CAP_READ | e::CAP_WRITE); }
        ca = e::wait(a) as i64;
    }
    if let Some(b) = b {
        if let Some(reqslot) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REQ) { let _ = e::cap_copy(reqslot, b, e::CAP_SEND | e::CAP_GRANT); }
        if let Some(repslot) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REP) { let _ = e::cap_copy(repslot, b, e::CAP_RECV | e::CAP_GRANT); }
        if let Some(pslot) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { let _ = e::cap_copy(pslot, b, e::CAP_READ | e::CAP_WRITE); }
        cb = e::wait(b) as i64;
    }
    e::log(0x6358 | (((ca as u64) & 0xf) << 16) | (((cb as u64) & 0xf) << 20));
    if ca == 0 && cb == 0 {
        e::log(0x635A); // FSCONC_OK
        e::exit(0)
    } else {
        e::log(0x635B); // FSCONC_BAD
        e::exit(1)
    }
}
