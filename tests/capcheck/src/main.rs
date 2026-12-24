//! capcheck — QEMU integration probe for coreland.
//!
//! Exercises the shared mechanism paths end to end on the real kernel:
//!   * startup page argv/env/caps (granted by init from the manifest);
//!   * Call/Reply on the timer service;
//!   * displayd INFO/ACQUIRE/GET_FRAME: the arena Frame is returned as an
//!     seL4 extra capability, installed into this task's receive slot
//!     (`easy_svc::ipc::RECV_SLOT`); we map it with Page_Map, write a pixel
//!     and unmap it again (no server-side VA assumption).
//!
//! Prints `[capcheck] ...` lines and the final `CAPCHECK_OK` / `CAPCHECK_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{ipc, session, startup};

const TIMER_NOW_NS: u32 = 1;
const DISPLAY_INFO: u32 = 1;
const DISPLAY_ACQUIRE: u32 = 2;
const DISPLAY_GET_FRAME: u32 = 10;

const FRAME_VA: u64 = 0x7000_7000_0000;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[capcheck] FAIL ");
    e::console_write(what);
    e::console_write(b"\nCAPCHECK_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps (see service.rs): [0] OwnEndpoint, [1] OwnReply,
        // [2] IF_DISPLAY_MGR (displayd), [3] IF_TIMER (timer),
        // [4] RAM untyped (20 bits).
        let display_ep = startup::cap_slot(2).unwrap_or(0);
        let timer_ep = startup::cap_slot(3).unwrap_or(0);
        if display_ep == 0 || timer_ep == 0 { fail(b"missing interface caps"); }

        let mut argv0 = [0u8; 32];
        let an = startup::argv(0, &mut argv0);
        e::console_write(b"[capcheck] argv0=");
        e::console_write(&argv0[..an]);
        e::console_write(b"\n");

        // Timer Call: monotonic ns must be non-zero.
        let tm = ipc::call(timer_ep, TIMER_NOW_NS as u64, &[], &[]);
        let tr = session::Reply(tm.get(0));
        if tr.is_err() || tr.value() == 0 { fail(b"timer NOW_NS"); }
        e::console_write(b"[capcheck] timer ns>0\n");

        // displayd INFO.
        let im = ipc::call(display_ep, DISPLAY_INFO as u64, &[], &[]);
        let ir = session::Reply(im.get(0));
        if ir.is_err() || ir.value() == 0 { fail(b"display INFO"); }
        let info = ir.value();
        e::console_write(b"[capcheck] display info w="); put_num(info & 0xffff);
        e::console_write(b" h="); put_num((info >> 16) & 0xffff);
        e::console_write(b"\n");

        // Acquire a buffer.
        let am = ipc::call(display_ep, DISPLAY_ACQUIRE as u64, &[0], &[]);
        let ar = session::Reply(am.get(0));
        if ar.is_err() { fail(b"display ACQUIRE"); }

        // OP_GET_FRAME: reply transfers the arena Frame cap; the kernel
        // installs it at RECV_SLOT (the Msg caps[0] / ncaps record it).
        let fm = ipc::call(display_ep, DISPLAY_GET_FRAME as u64, &[0], &[]);
        let fr = session::Reply(fm.get(0));
        if fr.is_err() { fail(b"display GET_FRAME reply"); }
        if fm.ncaps == 0 { fail(b"no Frame cap delivered"); }
        let cap = fm.caps[0];
        let va = match ipc::map_recv_frame(cap, FRAME_VA, ipc::CAP_RW()) {
            Some(p) => p,
            None => fail(b"Page_Map of received Frame failed"),
        };
        // The arena is at least one pixel buffer; write/read the first pixel
        // through our own mapping (zero-copy buffer handoff).
        let p = va as *mut u32;
        core::ptr::write_volatile(p, 0x00ff_00aa);
        let readback = core::ptr::read_volatile(p);
        let pa = e::frame_get_address(cap).unwrap_or(0);
        e::console_write(b"[capcheck] frame readback ok\n");
        if readback != 0x00ff_00aa { fail(b"Frame mapping readback mismatch"); }
        // Unmap and release the receive slot before returning.
        let _ = e::frame_unmap(cap);
        session::release_recv_slot();

        // Release the buffer and present one.
        let _ = ipc::call(display_ep, 3, &[ar.value() as u64], &[]); // OP_RELEASE

        // Dynamic object creation from the service's own RAM untyped: retype
        // a 4 KiB Frame, map it into our VSpace, write/read, unmap, delete.
        let ut_cap = startup::cap_slot(4).unwrap_or(0);
        if ut_cap == 0 { fail(b"missing RAM untyped cap"); }
        let frame = match easy_svc::caps::create_frame() {
            Ok(s) => s,
            Err(_) => fail(b"retype Frame from boot untyped"),
        };
        let self_va = 0x7000_8000_0000u64;
        if easy_svc::caps::frame_map(frame, e::SELF_VSPACE, self_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"Page_Map self retyped Frame");
        }
        let q = self_va as *mut u64;
        core::ptr::write_volatile(q, 0x1122_3344_5566_7788);
        if core::ptr::read_volatile(q) != 0x1122_3344_5566_7788 { fail(b"self Frame readback"); }
        let _ = e::frame_unmap(frame);
        let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
        e::console_write(b"[capcheck] untyped self-allocation ok\n");

        e::console_write(b"[capcheck] CAPCHECK_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[capcheck] panic\nCAPCHECK_FAIL\n");
    e::exit(127)
}
