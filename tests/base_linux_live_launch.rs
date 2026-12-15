//! base_linux_live_launch.rs — LIVENESS under base-linux, faithful peer-death.
//!
//! The launcher mints the request endpoint, grants it to the server (RECV) and the
//! caller (SEND), then RELINQUISHES its own copies (a real cap transfer: the grantor
//! does not keep a duplicate). So when the server is killed, the caller's blocked
//! read on its end sees EOF -> CALL_PEER_DIED. A second caller calls an ORPHAN
//! endpoint (nobody serves) with a deadline -> CALL_TIMEOUT. Success = LIVE_OK
//! (0x6390) iff both callers exit 0.
#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

include!("bl_live_srv_img.rs");  // const SRV: &[u8]
include!("bl_live_cla_img.rs");  // const CLA: &[u8]
include!("bl_live_clb_img.rs");  // const CLB: &[u8]

const LIVE_OK: u64 = 0x6390;
const LIVE_BAD: u64 = 0x639F;

fn main() -> ! {
    e::console_write(b"[baselinux] liveness: kill mid-call (peer-death) + orphan timeout\n");

    // Request endpoint (server RECV end, caller SEND end) and orphan endpoint.
    let req = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(LIVE_BAD | (1 << 16)); e::exit(1) } };
    let orph = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(LIVE_BAD | (2 << 16)); e::exit(1) } };
    // The server requires a notification cap (to signal "I owe a reply"); under
    // base-linux the launcher uses a timed kill instead, so just satisfy the lookup.
    let notif = match e::create_notification(0x0f) { Some(s) => s, None => { e::log(LIVE_BAD | (7 << 16)); e::exit(1) } };

    // Server: grant RECV on req + the notification, run it.
    let srv = match linux::spawn_suspended(SRV) { Some(p) => p, None => { e::log(LIVE_BAD | (3 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(srv, req, e::name_hash(b"req"), e::CAP_RECV | e::CAP_GRANT);
    let _ = linux::grant_hash(srv, notif, e::name_hash(b"notif"), e::CAP_GRANT);
    let _ = linux::release_child(srv);
    // Caller A: grant SEND on req, run it (will block in call()).
    let cla = match linux::spawn_suspended(CLA) { Some(p) => p, None => { e::log(LIVE_BAD | (4 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(cla, req, e::name_hash(b"req"), e::CAP_SEND | e::CAP_GRANT);
    // Caller B: grant SEND on orphan (nobody serves) -> times out.
    let clb = match linux::spawn_suspended(CLB) { Some(p) => p, None => { e::log(LIVE_BAD | (5 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(clb, orph, e::name_hash(b"req"), e::CAP_SEND | e::CAP_GRANT);
    let _ = linux::release_child(cla);
    let _ = linux::release_child(clb);

    // Relinquish the launcher's own endpoint copies: now only srv+cla hold req, and
    // only clb holds orph. Killing srv will EOF cla's end (peer death).
    let _ = linux::relinquish(req);
    // keep orph held by us so clb BUFFERS (reader exists) then TIMES OUT, not EPIPE

    // Give caller A time to enter its call (server has taken it), then KILL the
    // server: caller A's blocked read must return EOF -> CALL_PEER_DIED.
    e::sleep(1500);
    let _ = e::task_kill(srv as usize);

    let ca = linux::wait_child(cla as isize);
    let cb = linux::wait_child(clb as isize);
    e::log(0x6390 | ((ca as u64 & 0xf) << 16) | ((cb as u64 & 0xf) << 20));
    if ca == 0 && cb == 0 {
        e::log(LIVE_OK);
        e::exit(0);
    } else {
        e::log(LIVE_BAD | (6 << 16));
        e::exit(1);
    }
}

e::easy_entry!(main);
