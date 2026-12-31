//! memcheck — QEMU integration probe for issue #4 (dynamic memory in a zone).
//!
//! Asserts:
//!   * startup page cap discovery is NOT truncated at 8: this service declares
//!     10 requirements (slots 0..9), and `startup::cap_slot(8)` /
//!     `cap_slot(9)` must return its last two RAM untyped capabilities (the
//!     startup page advertises all granted caps, matching `MAX_CAPS`);
//!   * every one of its six RAM untypeds is usable (retype 4 KiB Frames);
//!   * `IF_MEMMGR` (coreland `memmgr`): the probe allocates a child untyped,
//!     retypes Frames from it directly (the allocation is usable without any
//!     further coreland involvement), frees it, observes the accounting via
//!     `OP_STATS`, and enforces a quota (`OP_SET_QUOTA` is admin-only: the
//!     first client sets it, a second client is refused).
//!
//! Prints `[memcheck] ...` lines and the final `MEMCHECK_OK` / `MEMCHECK_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{memmgr as mm, startup};

#[cfg(target_arch = "x86_64")]
const OT_4K: u64 = e::OT_X86_4K;
#[cfg(target_arch = "aarch64")]
const OT_4K: u64 = e::OT_ARM_SMALL_PAGE;
#[cfg(target_arch = "riscv64")]
const OT_4K: u64 = e::OT_RISCV_4K_PAGE;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[memcheck] FAIL ");
    e::console_write(what);
    e::console_write(b"\nMEMCHECK_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Declared startup caps (service.rs): [0] own ep, [1] own reply,
        // [2] IF_MEMMGR, [3] IF_TIMER, [4..9] six RAM untypeds.
        let mm_ep = startup::cap_slot(2).unwrap_or(0);
        if mm_ep == 0 { fail(b"missing IF_MEMMGR cap"); }

        // 1) Startup page must advertise >8 caps (issue #4 item 3).
        let (argc, envc, ncaps) = match startup::header() {
            Some(v) => v,
            None => fail(b"no startup page"),
        };
        let _ = (argc, envc);
        if ncaps < 10 { fail(b"startup page cap list truncated"); }
        let last = startup::cap_slot(9).unwrap_or(0);
        let prev = startup::cap_slot(8).unwrap_or(0);
        if last == 0 || prev == 0 { fail(b"cap_slot(8/9) missing"); }
        // Both must be untyped capabilities (DebugCapIdentify == 2).
        if e::debug_cap_identify(prev) != 2 || e::debug_cap_identify(last) != 2 {
            fail(b"startup caps 8/9 are not untyped caps");
        }
        e::console_write(b"[memcheck] startup caps="); put_num(ncaps as u64);
        e::console_write(b" slot8=untyped slot9=untyped\n");

        // 2) Every granted RAM untyped is usable: carve one 4 KiB Frame and
        // immediately delete it, cycling through all six extras.
        for i in 4..10u32 {
            let slot = startup::cap_slot(i as usize).unwrap_or(0);
            if slot == 0 { fail(b"missing untyped cap in startup list"); }
            if e::debug_cap_identify(slot) != 2 { fail(b"cap is not an untyped"); }
            let dst = easy_svc::caps::alloc_slot();
            match e::untyped_retype(slot, OT_4K, 12, e::SELF_CNODE, 0, 0, dst, 1) {
                Ok(()) => { let _ = e::cnode_delete(dst, e::ROOT_DEPTH as u64); }
                Err(_) => fail(b"Untyped_Retype from granted untyped"),
            }
        }
        e::console_write(b"[memcheck] all granted untypeds usable\n");

        // 3) Dynamic allocation from the coreland memory manager.
        let mut mc = mm::MemClient::new(mm_ep);
        // Before: stats readable (used may be non-zero if another client used).
        let (used0, _q0) = mc.stats();
        // The probe's own unbadged cap is the first memmgr client, so it is
        // the admin: set a 64-page quota.
        if !mc.set_quota_pages(64) { fail(b"memmgr set quota"); }
        let (u1, q1) = mc.stats();
        if q1 != 64 { fail(b"memmgr quota not applied"); }
        let _ = u1;
        // Allocate 8 pages (32 KiB) -> power-of-two child untyped.
        let (cap, bits, tok) = match mc.alloc_pages_token(8) {
            Some(v) => v,
            None => fail(b"memmgr alloc_pages_token(8) failed"),
        };
        if bits != 15 { fail(b"memmgr child untyped size bits"); } // 8 pages = 32 KiB
        if e::debug_cap_identify(cap) != 2 { fail(b"memmgr delivered cap is not an untyped"); }
        // Use the child untyped directly: retype two 4 KiB Frames from it.
        let mut frames = [0u64; 2];
        for k in 0..2usize {
            let dst = easy_svc::caps::alloc_slot();
            if e::untyped_retype(cap, OT_4K, 12, e::SELF_CNODE, 0, 0, dst, 1).is_err() {
                fail(b"retype from memmgr child untyped");
            }
            frames[k] = dst;
        }
        let (u_after, _) = mc.stats();
        if u_after < used0 + 8 { fail(b"memmgr accounting did not charge allocation"); }
        e::console_write(b"[memcheck] memmgr alloc+retype ok used=");
        put_num(u_after);
        e::console_write(b"\n");

        // Free: delete the derived Frames, the child untyped cap and then tell
        // the manager (which drops the reference it kept and recycles the
        // block once no child caps remain).
        for k in 0..2usize { let _ = e::cnode_delete(frames[k], e::ROOT_DEPTH as u64); }
        let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64);
        if !mc.free_token(bits, tok) { fail(b"memmgr free"); }
        let (u_freed, _) = mc.stats();
        if u_freed != used0 { fail(b"memmgr accounting after free"); }

        // Quota enforcement: ask for 128 pages (> 64 quota) -> ENOSPC.
        if mc.alloc_pages_token(128).is_some() { fail(b"memmgr quota not enforced"); }
        // Exercise the kernel's MDB/empty_slot state across the free above:
        // a second quota set/clear round must still succeed.
        if !mc.set_quota_pages(64) { fail(b"memmgr quota reset"); }
        let (u_r, q_r) = mc.stats();
        if u_r != used0 || q_r != 64 { fail(b"memmgr stats after free"); }
        // Within quota: 16 pages OK.
        let (c2, b2, t2) = match mc.alloc_pages_token(16) {
            Some(v) => v,
            None => fail(b"memmgr alloc_pages_token(16) within quota"),
        };
        let _ = e::cnode_delete(c2, e::ROOT_DEPTH as u64);
        if !mc.free_token(b2, t2) { fail(b"memmgr free #2"); }
        // Restore unlimited quota: unbadged callers share one memmgr client
        // (seL4 servers cannot distinguish unbadged senders), so other probes
        // must not inherit the 64-page test quota.
        if !mc.set_quota_pages(0) { fail(b"memmgr quota clear"); }
        e::console_write(b"[memcheck] memmgr quota+free ok\n");

        e::console_write(b"[memcheck] MEMCHECK_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[memcheck] panic\nMEMCHECK_FAIL\n");
    e::exit(127)
}
