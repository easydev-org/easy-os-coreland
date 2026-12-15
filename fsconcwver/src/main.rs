// fsconcwver — MULTI-CLIENT write concurrency verifier (parent). Runs as the
// minixfs init service. Spawns TWO worker PROCESSES that concurrently WRITE
// distinct files, read them back, and verify. Because minixfs is single-threaded
// it serializes requests at the server, but the clients race on the shared
// reply endpoint; a crossed/failed reply corrupts a write or read. Success:
// FSCONCW_OK (0x6380) iff BOTH workers exit 0.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

const WA: &[u8] = include_bytes!("fsconcw_worker.elf");

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6381); // FSCONCW_UP
    let mut ca = 1i64;
    let mut cb = 1i64;
    let a = e::spawn(WA);
    if let Some(a) = a {
        if let Some(s) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REQ) { let _ = e::cap_copy(s, a, e::CAP_SEND | e::CAP_GRANT); }
        if let Some(s) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REP) { let _ = e::cap_copy(s, a, e::CAP_RECV | e::CAP_GRANT); }
        if let Some(s) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { let _ = e::cap_copy(s, a, e::CAP_READ | e::CAP_WRITE); }
        ca = e::wait(a) as i64;
    }
    let b = e::spawn(WA);
    if let Some(b) = b {
        if let Some(s) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REQ) { let _ = e::cap_copy(s, b, e::CAP_SEND | e::CAP_GRANT); }
        if let Some(s) = e::find_cap_nth(e::CAP_ENDPOINT, manifest::endpoint::REP) { let _ = e::cap_copy(s, b, e::CAP_RECV | e::CAP_GRANT); }
        if let Some(s) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { let _ = e::cap_copy(s, b, e::CAP_READ | e::CAP_WRITE); }
        cb = e::wait(b) as i64;
    }
    e::log(0x6382 | (((ca as u64) & 0xf) << 16) | (((cb as u64) & 0xf) << 20));
    if ca == 0 && cb == 0 { e::log(0x6380); e::exit(0) } else { e::log(0x6383); e::exit(1) }
}
