//! unixprobe — QEMU regression for AF_UNIX socketpair + SCM_RIGHTS capability
//! passing (POSIX gap 10.5) via `unixd` (IF_AF_UNIX = 24).
//!
//! Checks:
//!   * OP_PAIR creates a socketpair, both ids distinct;
//!   * OP_SEND(a, "hello") -> OP_RECV(b) returns "hello";
//!   * SCM_RIGHTS: OP_SEND_CAPS(a, cap) with a real Frame capability, then
//!     OP_RECV_CAPS(b) returns that capability as an seL4 extra cap; the
//!     receiver can `frame_get_address` it (the Frame cap was really
//!     transferred, not just a number);
//!   * OP_CLOSE(b) -> OP_SEND(a) yields EPIPE;
//!   * OP_CHECK_ZONE delegates to zoned OP_CHECK_EDGE (same zone allowed).
//! Prints `UNIXPROBE_OK` / `UNIXPROBE_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::unixsock;
use easy_svc::{caps, errno, ipc, session, startup};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn fail(what: &[u8]) -> ! {
    e::console_write(b"[unixprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nUNIXPROBE_FAIL\n");
    e::exit(1)
}
fn ok_word(m: &ipc::Msg) -> Result<u64, u32> {
    let r = session::Reply(m.get(0));
    if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_AF_UNIX (unixd).
        let ep = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 { fail(b"missing IF_AF_UNIX cap"); }

        // 1) socketpair.
        let m = ipc::call(ep, unixsock::OP_PAIR as u64, &[], &[]);
        let ids = match ok_word(&m) { Ok(v) => v, Err(_) => fail(b"OP_PAIR") };
        let a = (ids & 0xffff_ffff) as u64;
        let b = (ids >> 32) as u64;
        if a == b { fail(b"pair ids equal"); }

        // 2) send bytes on a, receive on b through a real Frame cap.
        let f_tx = match caps::create_frame() { Ok(f) => f, Err(_) => fail(b"create_frame tx") };
        let f_rx = match caps::create_frame() { Ok(f) => f, Err(_) => fail(b"create_frame rx") };
        let va_tx = 0x31_0000_0000u64;
        let va_rx = 0x31_0000_1000u64;
        if caps::frame_map(f_tx, e::SELF_VSPACE, va_tx, e::CAP_READ_WRITE, 0).is_err() { fail(b"map tx"); }
        if caps::frame_map(f_rx, e::SELF_VSPACE, va_rx, e::CAP_READ_WRITE, 0).is_err() { fail(b"map rx"); }
        let msg = b"hello unix";
        core::ptr::copy_nonoverlapping(msg.as_ptr(), va_tx as *mut u8, msg.len());
        let m = ipc::call(ep, unixsock::OP_SEND as u64, &[a, msg.len() as u64], &[f_tx]);
        if ok_word(&m).unwrap_or(0) != msg.len() as u64 { fail(b"OP_SEND"); }
        let m = ipc::call(ep, unixsock::OP_RECV as u64, &[b, 64], &[f_rx]);
        if ok_word(&m).unwrap_or(0) != msg.len() as u64 { fail(b"OP_RECV len"); }
        let got = core::slice::from_raw_parts(va_rx as *const u8, msg.len());
        if got != msg { fail(b"OP_RECV data"); }
        e::console_write(b"[unixprobe] socketpair send/recv ok\n");

        // 3) SCM_RIGHTS: pass the tx Frame capability to the peer and check
        //    the receiver gets a real Frame cap (same physical address).
        let pa_before = match e::frame_get_address(f_tx) { Ok(p) => p, Err(_) => fail(b"frame_get_address tx") };
        let m = ipc::call(ep, unixsock::OP_SEND_CAPS as u64, &[a], &[f_tx]);
        if ok_word(&m).is_err() { fail(b"OP_SEND_CAPS"); }
        let m = ipc::call(ep, unixsock::OP_RECV_CAPS as u64, &[b], &[]);
        let n = match ok_word(&m) { Ok(v) => v, Err(_) => fail(b"OP_RECV_CAPS") };
        if n != 1 { fail(b"OP_RECV_CAPS count"); }
        // The kernel installed the transferred cap into our receive slot.
        let recv_cap = ipc::RECV_SLOT;
        let kind = e::debug_cap_identify(recv_cap);
        if kind == 0 { fail(b"SCM_RIGHTS no cap installed"); }
        // It is a Frame (cap tag 1) with the same physical address.
        if kind != 1 { e::console_write(b"[unixprobe] kind="); put_num(kind as u64); e::console_write(b"\n"); fail(b"SCM_RIGHTS not a frame"); }
        let pa_after = match e::frame_get_address(recv_cap) { Ok(p) => p, Err(_) => fail(b"frame_get_address recv") };
        if pa_after != pa_before { fail(b"SCM_RIGHTS frame address mismatch"); }
        // Clean up: the cap in RECV_SLOT must be removed before the next call
        // receives another (session::serve does the same after each request).
        let _ = e::cnode_delete(recv_cap, e::ROOT_DEPTH as u64);
        e::console_write(b"[unixprobe] SCM_RIGHTS frame cap transfer ok\n");

        // 4) close the peer -> sending yields EPIPE.
        let m = ipc::call(ep, unixsock::OP_CLOSE as u64, &[b], &[]);
        if ok_word(&m).is_err() { fail(b"OP_CLOSE"); }
        let m = ipc::call(ep, unixsock::OP_SEND as u64, &[a, 4], &[f_tx]);
        match ok_word(&m) { Err(er) if er == errno::EPIPE => {} _ => fail(b"send after close not EPIPE") }

        // 5) cross-zone authorization delegates to zoned OP_CHECK_EDGE.
        let m = ipc::call(ep, unixsock::OP_CHECK_ZONE as u64, &[0, 0], &[]);
        if ok_word(&m).unwrap_or(0) != 1 { fail(b"OP_CHECK_ZONE same zone"); }

        e::console_write(b"[unixprobe] close/EPIPE + zone check ok\n");
        e::console_write(b"UNIXPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[unixprobe] panic\nUNIXPROBE_FAIL\n");
    e::exit(127)
}
