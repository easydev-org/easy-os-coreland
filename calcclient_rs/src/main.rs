//! Calc client (ring 3, safe Rust). Uses the IDL-generated interface: the same
//! generated `Client` trait the server's IDL defines, invoked through a Session.
//! Verifies Add and Mul via typed calls.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;

mod calc_rpc {
    include!("../../build/calc_rpc.rs");
}
use calc_rpc::Client;
e::impl_client_for_session!(calc_rpc::Client);

// Endpoints discovered by capability order (no numeric ids): EP#0 request SEND,
// EP#1 reply RECV, granted by the launcher as Endpoint objects.
#[inline] fn req_ep() -> u64 { e::endpoint_named(manifest::endpoint::REQ).unwrap_or(u64::MAX) }
#[inline] fn rep_ep() -> u64 { e::endpoint_named(manifest::endpoint::REP).unwrap_or(u64::MAX) }

#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
#[allow(unsafe_code)]
pub extern "C" fn _start() -> ! {
    let sess = e::Session::new(req_ep(), rep_ep());

    // Typed RPC calls provided by the generated Client trait.
    let sum = sess.add(20, 22); // 42
    let prod = sess.mul(6, 7); // 42
    // Fallible RPC: Ok path and Err path, checked with Result.
    let div_ok = sess.div(84, 2) == Ok(42);
    let div_err = sess.div(1, 0) == Err(calc_rpc::Error::DivByZero);
    // Struct params/returns: norm(Point) and make(a,b)->Point.
    let p = calc_rpc::Point { x: 3, y: 4 };
    let norm = sess.norm(p); // 9 + 16 = 25
    let made = sess.make(7, 9); // Point{x:7,y:9}
    let nc = sess.next_color(calc_rpc::Color::Red); // -> Green
    // Variable-length `buffer` param now travels via a shared dataspace (zero-copy,
    // no 56-byte inline limit). Use 300 bytes to prove it exceeds the old cap.
    let big = [0xA5u8; 300];
    let blen = sess.count_bytes(&big);              // shared-buffer datagram -> 300
    let seg = calc_rpc::Seg {
        a: calc_rpc::Point { x: 0, y: 0 },
        b: calc_rpc::Point { x: 3, y: 4 },
    };
    let segd = sess.seg_len2(seg); // nested struct -> 25
    // WIDE method: 2 structs (64 bits) via SYS_CALLV multi-word transport.
    let d2 = sess.dist2(calc_rpc::Point { x: 0, y: 0 }, calc_rpc::Point { x: 3, y: 4 }); // 25

    let ok = sum == 42 && prod == 42 && div_ok && div_err && norm == 25
        && made == (calc_rpc::Point { x: 7, y: 9 }) && d2 == 25 && nc == calc_rpc::Color::Green && blen == 300 && segd == 25;
    if ok {
        e::log(0x6330); // CALC_OK
    } else {
        e::log(0x63BA); // CALC_BAD
    }
    sess.stop();
    e::exit(if ok { 0 } else { 1 })
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
