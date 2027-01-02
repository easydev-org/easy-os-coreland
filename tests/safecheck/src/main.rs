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
#[allow(dead_code, non_camel_case_types)]
mod timer_idl;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use easyrt::safe::{Dma, Endpoint, Frame, Message, Mmio, ProcessBuilder, Rights, Untyped};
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

    // 1b2) easyos P1-2: timerd OP_SLEEP_MS uses the kernel notification timer
    // (SYS_EXT_NTFN_TIMEOUT) instead of a yield-poll loop. Sleep 20 ms and
    // check the monotonic clock advanced.
    let n0 = match tclient.now_ns() { Ok(v) => v, _ => fail(b"TimerClient::now_ns pre-sleep") };
    if tclient.sleep_ms(20).is_err() { fail(b"TimerClient::sleep_ms"); }
    let n1 = match tclient.now_ns() { Ok(v) => v, _ => fail(b"TimerClient::now_ns post-sleep") };
    if n1.saturating_sub(n0) < 10_000_000 { fail(b"timer sleep too short"); }
    easyrt::console_write(b"[safecheck] timer sleep ok\n");

    // 1c) IDL-generated safe client (easy-svc/idlgen_safe.py over
    // easy-svc/idl/timer.idl): the same timer endpoint through a generated
    // typed client with pure codecs, in safe Rust.
    let timer_ep = match Endpoint::borrow_slot(startup::cap_slot(3).unwrap_or(0)) {
        Ok(e) => e,
        Err(_) => fail(b"Endpoint::from_slot(timer) #3"),
    };
    let idl = timer_idl::TimerClient::new(timer_ep);
    let ins = idl.now_ns();
    let ihz = idl.hz();
    let ims = idl.now_ms();
    if ins == 0 || ihz != 100 || ims == 0 { fail(b"IDL TimerClient"); }
    if timer_idl::split_sleep_ms(timer_idl::args_sleep_ms(0x1234)) != (0x1234u32,) {
        fail(b"IDL codecs");
    }
    easyrt::console_write(b"[safecheck] idl generated client ok\n");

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
    easyrt::console_write(b"[safecheck] safe frame map/unmap ok\n");

    // 2b) Safe MMIO window + DMA buffer over frames retyped from untyped B.
    // (Device-frame mapping uses the same Page_Map path; RAM frames prove the
    // volatile register and phys/VA plumbing without a device grant.)
    let mmio = match ut_b.retype_frame() {
        Ok(f) => match Mmio::map(f, MAP_VA + 0x1000, Rights::READ_WRITE, &ut_b) {
            Ok(m) => m, Err(_) => fail(b"Mmio::map"),
        },
        Err(_) => fail(b"Mmio retype_frame"),
    };
    if mmio.write32(0x10, 0xDEAD_BEEF).is_err() || mmio.read32(0x10) != Ok(0xDEAD_BEEF) {
        fail(b"Mmio rw32");
    }
    if mmio.write64(0x40, 0x0123_4567_89AB_CDEF).is_err()
        || mmio.read64(0x40) != Ok(0x0123_4567_89AB_CDEF)
    { fail(b"Mmio rw64"); }
    if mmio.read32(0x1000).is_ok() { fail(b"Mmio bounds"); }
    drop(mmio);
    let dma = match ut_b.retype_frame() {
        Ok(f) => match Dma::new(f, MAP_VA + 0x2000, Rights::READ_WRITE, &ut_b) {
            Ok(d) => d, Err(_) => fail(b"Dma::new"),
        },
        Err(_) => fail(b"Dma retype_frame"),
    };
    if dma.phys() == 0 || dma.phys_at(0x100) != Ok(dma.phys() + 0x100) { fail(b"Dma phys"); }
    drop(dma);
    easyrt::console_write(b"[safecheck] safe mmio/dma ok\n");

    // 2c) Safe ProcessBuilder: CNode + TCB + SchedContext + IPC buffer + stack
    // built entirely through easyrt::safe, then suspended before start.
    let proc = match ProcessBuilder::new(&ut_b, 0x8000_0000_0000)
        .ipc_buffer_va(MAP_VA + 0x5000)
        .stack(MAP_VA + 0x6000, 2)
        .priority(100)
        .build()
    {
        Ok(p) => p, Err(_) => fail(b"ProcessBuilder::build"),
    };
    if proc.ipc_va() != MAP_VA + 0x5000 { fail(b"ProcessBuilder ipc_va"); }
    if proc.stack_top() != MAP_VA + 0x8000 - 16 { fail(b"ProcessBuilder stack_top"); }
    if proc.tcb().suspend().is_err() { fail(b"ProcessBuilder suspend"); }
    drop(proc);
    easyrt::console_write(b"[safecheck] safe process builder ok\n");

    // 2d) Interop + slot reuse (kernel #36/#37): batched retype into explicit
    // slots, borrowed Frame mapping, raw slot access and into_raw.
    let base = match easyrt::safe::reserve_slots(4) {
        Some(b) => b,
        None => fail(b"reserve_slots"),
    };
    if ut_b.retype_frames_at(base, 4).is_err() { fail(b"retype_frames_at"); }
    {
        let fb = match Frame::from_slot_borrowed(base) { Ok(f) => f, Err(_) => fail(b"Frame::from_slot_borrowed") };
        if fb.slot() != base { fail(b"Frame::slot"); }
        let mut mr = match fb.map_ref(&easyrt::safe::VSpace::root(), MAP_VA + 0x3000, Rights::READ_WRITE, &ut_b) {
            Ok(m) => m, Err(_) => fail(b"Frame::map_ref"),
        };
        mr.bytes_mut()[0] = 0x5A;
        if mr.bytes()[0] != 0x5A { fail(b"MappedRef rw"); }
        drop(mr);
        // The borrowed cap is still alive after the mapping dropped.
        if easyrt::safe::cap_identify(base) != 1 { fail(b"borrowed frame kept"); }
    }
    for i in 0..4u64 {
        let _ = easyrt::safe::delete_slot(base + i);
        easyrt::safe::release_slot(base + i);
    }
    // Slot reuse: allocating/dropping 3000 endpoints recycles slots instead of
    // exhausting the tracked table (all <= 4096 slots stay usable).
    for i in 0..3000u32 {
        let ep = match ut_b.retype_endpoint() { Ok(e) => e, Err(_) => fail(b"retype_endpoint loop") };
        if ep.slot() == 0 || ep.slot() >= 4096 { fail(b"endpoint slot range"); }
        drop(ep);
        let _ = i;
    }
    easyrt::console_write(b"[safecheck] safe interop/slot-reuse ok\n");
    drop(ut_b);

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

    // 3b) Heap growth past the old 16 MiB ceiling (issue #6/#36): a 20 MiB
    // Vec must succeed now that slots are reused and chunks are sized to the
    // request (memmgr pool is 32 MiB in tests/qemu_system.ncl).
    let mut big: Vec<u8> = Vec::new();
    if big.try_reserve_exact(20 * 1024 * 1024).is_err() { fail(b"big Vec reserve 20 MiB"); }
    for i in 0..20 * 1024 * 1024usize { big.push((i & 0xff) as u8); }
    if big.len() != 20 * 1024 * 1024 || big[12345] != (12345 & 0xff) as u8 { fail(b"big Vec content"); }
    easyrt::console_write(b"[safecheck] heap >16MiB ok bytes=");
    put_num(big.len() as u64);
    easyrt::console_write(b" chunks=");
    put_num(easy_alloc::grow_chunks() as u64);
    easyrt::console_write(b"\n");

    easyrt::console_write(b"[safecheck] SAFECHECK_OK\n");
    loop { easyrt::safe::yield_now(); }
}

easyrt::easy_entry!(main);

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[safecheck] panic at ");
    if let Some(l) = info.location() {
        easyrt::console_write(l.file().as_bytes());
        easyrt::console_write(b":");
        put_num(l.line() as u64);
    }
    if let Some(m) = info.message().as_str() {
        easyrt::console_write(b" msg=");
        easyrt::console_write(m.as_bytes());
    }
    easyrt::console_write(b"\nSAFECHECK_FAIL\n");
    easyrt::exit(127)
}
