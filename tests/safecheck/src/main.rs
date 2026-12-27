//! safecheck — QEMU probe for the safe-Rust service layer (stage 1).
//!
//! This binary is `#![deny(unsafe_code)]`: it uses only `easyrt::safe`
//! (typed capabilities / RAII), `easy-alloc` (`alloc` + memmgr growth) and
//! `easy_svc::startup` (read-only startup page). If the boundary is real, a
//! downstream service can be written entirely in safe Rust.
//!
//! Checks:
//!   * startup caps resolve to typed capabilities (Endpoint, Untyped);
//!   * Endpoint::call to `timer` returns a monotonic timestamp;
//!   * Untyped -> Frame -> map_self -> MappedFrame::bytes_mut read/write;
//!   * `alloc::vec::Vec` grows through `memmgr` (init_memmgr) past the
//!     static heap and keeps its contents;
//!   * `alloc::collections::BTreeMap` works.
//!
//! Prints `[safecheck] ...` and `SAFECHECK_OK` / `SAFECHECK_FAIL`.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod service;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use easyrt::safe::{Endpoint, Frame, Message, Rights, Untyped};
use easy_svc::startup;

const TIMER_NOW_NS: u64 = 1;
const MAP_VA: u64 = 0x6000_0000_0000;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; easyrt::console_put(b[n]); }
}

fn fail(what: &[u8]) -> ! {
    easyrt::console_write(b"[safecheck] FAIL ");
    easyrt::console_write(what);
    easyrt::console_write(b"\nSAFECHECK_FAIL\n");
    easyrt::exit(1)
}

fn main() -> ! {
    // Startup caps (service.rs): [0] own ep, [1] own reply, [2] IF_MEMMGR,
    // [3] IF_TIMER, [4] untyped A (allocator page tables), [5] untyped B.
    let mm_slot = startup::cap_slot(2).unwrap_or(0);
    let timer_slot = startup::cap_slot(3).unwrap_or(0);
    let ut_a_slot = startup::cap_slot(4).unwrap_or(0);
    let ut_b_slot = startup::cap_slot(5).unwrap_or(0);
    if mm_slot == 0 || timer_slot == 0 || ut_a_slot == 0 || ut_b_slot == 0 {
        fail(b"missing startup caps");
    }

    // 1) Typed endpoint + call into the timer service.
    let timer = match Endpoint::from_slot(timer_slot) {
        Ok(e) => e,
        Err(_) => fail(b"Endpoint::from_slot(timer)"),
    };
    let reply: Message = timer.call(TIMER_NOW_NS, &[]);
    if reply.word(0) == 0 { fail(b"timer NOW_NS returned 0"); }
    easyrt::console_write(b"[safecheck] safe endpoint call ok\n");

    // 1b) Typed timer client (easy_svc::timer::TimerClient) owning the timer
    // endpoint capability: the service itself stays safe Rust.
    let tclient = easy_svc::timer::TimerClient::new(timer);
    let ns1 = match tclient.now_ns() { Ok(v) if v > 0 => v, _ => fail(b"TimerClient::now_ns") };
    let hz = match tclient.hz() { Ok(v) if v == 100 => v, _ => fail(b"TimerClient::hz") };
    let ns2 = match tclient.now_ns() { Ok(v) if v >= ns1 => v, _ => fail(b"TimerClient::now_ns #2") };
    let _ = (hz, ns2);
    easyrt::console_write(b"[safecheck] typed timer client ok\n");

    // 2) Untyped -> Frame -> MappedFrame (RAII) -> safe byte slices.
    let ut_b = match Untyped::from_slot(ut_b_slot) {
        Ok(u) => u,
        Err(_) => fail(b"Untyped::from_slot(B)"),
    };
    let frame: Frame = match ut_b.retype_frame() {
        Ok(f) => f,
        Err(_) => fail(b"retype_frame"),
    };
    let mut mapped = match frame.map_self(MAP_VA, Rights::READ_WRITE, &ut_b) {
        Ok(m) => m,
        Err(_) => fail(b"Frame::map_self"),
    };
    {
        let b = mapped.bytes_mut();
        for (i, x) in b.iter_mut().enumerate().take(4096) { *x = (i & 0xff) as u8; }
    }
    {
        let b = mapped.bytes();
        let mut ok = true;
        for (i, &x) in b.iter().enumerate().take(4096) {
            if x != (i & 0xff) as u8 { ok = false; }
        }
        if !ok { fail(b"MappedFrame readback"); }
    }
    drop(mapped); // Page_Unmap on Drop
    drop(ut_b);
    easyrt::console_write(b"[safecheck] safe frame map/unmap ok\n");

    // 3) Safe allocator: Vec/BTreeMap grow through memmgr. The allocator
    // adopts the page-table untyped (slot 4) on first growth.
    easy_alloc::init_memmgr(mm_slot, ut_a_slot);

    let mut v: Vec<u64> = Vec::new();
    for i in 0..20_000u64 {
        v.push(i.wrapping_mul(0x9e37_79b9));
        if i % 500 == 0 { easyrt::safe::yield_now(); }
    }
    let mut sum = 0u64;
    for (i, &x) in v.iter().enumerate() {
        if x != (i as u64).wrapping_mul(0x9e37_79b9) { fail(b"Vec content after growth"); }
        sum = sum.wrapping_add(x);
    }
    if easy_alloc::grow_chunks() == 0 { fail(b"allocator did not grow through memmgr"); }
    let mut m: BTreeMap<u64, u64> = BTreeMap::new();
    for i in 0..500u64 { m.insert(i, i * 3); }
    for i in 0..500u64 {
        if m.get(&i) != Some(&(i * 3)) { fail(b"BTreeMap content"); }
    }
    easyrt::console_write(b"[safecheck] safe alloc via memmgr ok chunks=");
    put_num(easy_alloc::grow_chunks() as u64);
    easyrt::console_write(b" sum=");
    put_num(sum);
    easyrt::console_write(b"\n");

    easyrt::console_write(b"[safecheck] SAFECHECK_OK\n");
    loop { easyrt::safe::yield_now(); }
}

easyrt::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[safecheck] panic\nSAFECHECK_FAIL\n");
    easyrt::exit(127)
}
