//! livever — liveness / crash-resilience test.
//!
//! Proves two guarantees that make "the service crashed / hung" a recoverable
//! error instead of a permanent deadlock:
//!   A) PEER DEATH: a Caller blocked in Call() whose server is KILLED mid-call
//!      gets CALL_PEER_DIED (kernel wakes it), not an eternal block.
//!   B) TIMEOUT: a Call to an endpoint nobody serves returns CALL_TIMEOUT after a
//!      deadline, not an eternal block.
//! Success = LIVE_OK (0x6390).
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const SRV: &[u8] = include_bytes!("srv.elf");
const CLA: &[u8] = include_bytes!("clia.elf");
const CLB: &[u8] = include_bytes!("clib.elf");

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6394); // LAUNCH
    // Server request endpoint (clia calls this; the server takes ONE then wedges).
    let req_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s,
        None => { e::log(0x63C1); e::exit(1) }
    };
    // Orphan endpoint: NOTHING ever receives here (clib times out on it).
    let orph_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s,
        None => { e::log(0x63C2); e::exit(1) }
    };
    // Server signals this once it holds the Call (owes a reply); we then kill it.
    let notif = match e::create_notification(0x0f) {
        Some(s) => s,
        None => { e::log(0x63C3); e::exit(1) }
    };

    let srv = match e::spawn_suspended(SRV) { Some(t) => t, None => { e::log(0x63C4); e::exit(1) } };
    let _ = e::cap_copy_named(req_slot, srv, e::CAP_RECV | e::CAP_GRANT, manifest::endpoint::REQ);
    let _ = e::cap_copy(notif, srv, e::CAP_GRANT);
    let _ = e::start_task(srv);
    let cla = match e::spawn_suspended(CLA) { Some(t) => t, None => { e::log(0x63C5); e::exit(1) } };
    let clb = match e::spawn_suspended(CLB) { Some(t) => t, None => { e::log(0x63C6); e::exit(1) } };
    let _ = e::cap_copy_named(req_slot, cla, e::CAP_SEND | e::CAP_GRANT, manifest::endpoint::REQ);
    let _ = e::cap_copy_named(orph_slot, clb, e::CAP_SEND | e::CAP_GRANT, manifest::endpoint::REQ);
    let _ = e::start_task(cla);
    let _ = e::start_task(clb);

    // Wait until the server HAS the call (owes a reply), then kill it mid-call.
    let _ = e::wait_notify(notif);
    let killed = e::task_kill(srv);
    e::log(0x6397 | ((killed as u64) << 16)); // SRV_KILLED=1?

    let ca = e::wait(cla) as i64;
    let cb = e::wait(clb) as i64;
    if ca == 0 && cb == 0 {
        e::log(0x6390); // LIVE_OK
        e::exit(0)
    } else {
        e::log(0x639F | ((ca as u64 & 0xf) << 16) | ((cb as u64 & 0xf) << 20));
        e::exit(1)
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
