//! easy-svc-c — C ABI thin layer over `easy-svc` (P1-6).
//!
//! Exposes the session protocol to C servers/clients (see `easy-svc/c/easy_svc.h`):
//!   * `easy_svc_serve(ep_slot, reply_slot, handler, ctx)`: the session loop;
//!     each request is decoded into `struct easy_svc_req` and the handler
//!     fills the one-word reply envelope;
//!   * `easy_svc_call(...)`: one Call with optional extra caps, returns the
//!     reply envelope word;
//!   * startup page helpers (`cap_slot`, argv/env), console and clock.
//!
//! The crate is a `staticlib` for `x86_64-unknown-none`; a C program links it
//! together with its own `_start` (see `easy-svc/c/README.md`).

#![no_std]
#![allow(unsafe_code)]

use core::ffi::c_void;

/// One request passed to a C handler (must match `struct easy_svc_req` in
/// `easy_svc.h`).
#[repr(C)]
pub struct EasySvcReq {
    pub op: u32,
    pub arg: u32,
    pub badge: u64,
    pub words: *const u64,
    pub nwords: u32,
    pub cap0: u64,
}

/// C server handler type.
pub type EasySvcHandler = extern "C" fn(ctx: *mut c_void, req: *const EasySvcReq,
                                        out: *mut u64, nout: *mut u32) -> i32;

/// Reply envelope helpers (match `easy_svc::session::Reply`).
const REPLY_ERR_BIT: u64 = 1 << 63;
const ENOSYS: u32 = 38;

/// Run the session loop on the startup caps `ep_slot` (own endpoint) and
/// `reply_slot` (own Reply object). Never returns.
#[no_mangle]
pub extern "C" fn easy_svc_serve(ep_slot: u64, reply_slot: u64,
                                 handler: EasySvcHandler, ctx: *mut c_void) -> ! {
    unsafe {
        easy_svc::ipc::set_recv_slot(easyrt::SELF_CNODE, easy_svc::ipc::RECV_SLOT,
                                     easyrt::ROOT_DEPTH as u64);
    }
    loop {
        let m = unsafe { easy_svc::ipc::recv(ep_slot, reply_slot) };
        let req = easy_svc::session::decode(&m);
        let cap0 = if req.ncaps > 0 { req.caps[0] } else { 0 };
        let creq = EasySvcReq {
            op: req.op,
            arg: req.arg,
            badge: req.badge,
            words: req.words.as_ptr(),
            nwords: req.nwords as u32,
            cap0,
        };
        let mut out = [0u64; 1];
        let mut nout = 1u32;
        let ok = handler(ctx, &creq, out.as_mut_ptr(), &mut nout);
        if m.ncaps > 0 { unsafe { easy_svc::session::release_recv_slot(); } }
        let word = if ok != 0 {
            out[0]
        } else {
            REPLY_ERR_BIT | ENOSYS as u64
        };
        unsafe { easy_svc::ipc::reply(reply_slot, 0, &[word]) };
    }
}

/// Send one Call with optional extra caps and return the reply envelope word.
#[no_mangle]
pub extern "C" fn easy_svc_call(ep_slot: u64, op: u32,
                                words: *const u64, nwords: u32,
                                caps: *const u64, ncaps: u32) -> u64 {
    let nw = (nwords as usize).min(16);
    let mut w = [0u64; 16];
    if !words.is_null() {
        for i in 0..nw { w[i] = unsafe { *words.add(i) }; }
    }
    let nc = (ncaps as usize).min(3);
    let mut c = [0u64; 3];
    if !caps.is_null() {
        for i in 0..nc { c[i] = unsafe { *caps.add(i) }; }
    }
    let m = unsafe { easy_svc::ipc::call(ep_slot, op as u64, &w[..nw], &c[..nc]) };
    m.get(0)
}

/// Initialize the easyos runtime from the bootinfo pointer passed to `_start`.
/// A C program's `_start(bootinfo)` calls this first (like `easy_entry!`).
#[no_mangle]
pub extern "C" fn easy_svc_c_init(bootinfo: u64) {
    unsafe { easyrt::init_bootinfo(bootinfo); }
}

/// Startup page: capability slot at `index`.
#[no_mangle]
pub extern "C" fn easy_svc_cap_slot(index: u32) -> u64 {
    easy_svc::startup::cap_slot(index as usize).unwrap_or(0)
}

/// Startup page: number of argv entries (excluding argv[0]).
#[no_mangle]
pub extern "C" fn easy_svc_startup_argc() -> u32 {
    let n = match easy_svc::startup::header() { Some((a, _, _)) => a, None => 0 };
    if n > 0 { (n - 1) as u32 } else { 0 }
}

/// Startup page: copy argv[index + 1] into `dst` (NUL-terminated); returns length.
#[no_mangle]
pub extern "C" fn easy_svc_startup_argv(index: u32, dst: *mut u8, max: u32) -> u32 {
    if dst.is_null() || max == 0 { return 0; }
    let out = unsafe { core::slice::from_raw_parts_mut(dst, max as usize) };
    let n = easy_svc::startup::argv(index as usize + 1, out);
    if n < out.len() { out[n] = 0; }
    n as u32
}

/// Startup page: copy env[index] into `dst` (NUL-terminated); returns length.
#[no_mangle]
pub extern "C" fn easy_svc_startup_env(index: u32, dst: *mut u8, max: u32) -> u32 {
    if dst.is_null() || max == 0 { return 0; }
    let out = unsafe { core::slice::from_raw_parts_mut(dst, max as usize) };
    let n = easy_svc::startup::env(index as usize, out);
    if n < out.len() { out[n] = 0; }
    n as u32
}

/// Write bytes to the console.
#[no_mangle]
pub extern "C" fn easy_svc_console_write(s: *const u8, len: u32) {
    if s.is_null() || len == 0 { return; }
    let b = unsafe { core::slice::from_raw_parts(s, len as usize) };
    easyrt::console_write(b);
}

/// Monotonic clock in nanoseconds.
#[no_mangle]
pub extern "C" fn easy_svc_clock_ns() -> u64 {
    easyrt::clock::now_ns()
}

/// Rust panic handler for the staticlib (C has no unwinding).
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[easy-svc-c] panic\n");
    loop { unsafe { easyrt::yield_now(); } }
}
