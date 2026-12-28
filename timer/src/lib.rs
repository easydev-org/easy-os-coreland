//! timer server logic (monotonic time / sleep).
//!   OP_NOW_NS(1), OP_NOW_MS(2), OP_SLEEP_MS(3) arg=ms, OP_HZ(4)

#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

pub const OP_NOW_NS: u32 = 1;
pub const OP_NOW_MS: u32 = 2;
pub const OP_SLEEP_MS: u32 = 3;
pub const OP_HZ: u32 = 4;

#[cfg(target_arch = "riscv64")]
const CLOCK_VA: u64 = 0x23_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CLOCK_VA: u64 = 0x80_2000_0000;

#[inline]
fn clk(word: usize) -> u64 {
    #[cfg(target_os = "linux")]
    { let _ = word; easyrt::linux::mono_ns() }
    #[cfg(not(target_os = "linux"))]
    { unsafe { core::ptr::read_volatile((CLOCK_VA as usize + word * 8) as *const u64) } }
}

pub struct TimerSrv;
impl Server for TimerSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            OP_NOW_NS => Ok(clk(7)),
            OP_NOW_MS => Ok(clk(7) / 1_000_000),
            OP_HZ => Ok(100),
            OP_SLEEP_MS => {
                let deadline = clk(7).saturating_add(req.arg as u64 * 1_000_000);
                while clk(7) < deadline { unsafe { e::yield_now(); } }
                Ok(0)
            }
            _ => Err(easy_svc::errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

pub fn run() -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[timer] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, TimerSrv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use easy_svc::{session, Request};

    fn req(op: u32, arg: u32) -> Request {
        let mut w = [0u64; easy_svc::ipc::MSG_WORDS];
        w[0] = arg as u64;
        Request { op, arg, words: w, nwords: 1, caps: [0; 3], ncaps: 0, badge: 0, info: 0 }
    }
    fn ok(a: session::Action) -> u64 {
        match a { session::Action::Reply(r) => { assert!(!r.is_err(), "errno {}", r.errno()); r.value() }, _ => panic!() }
    }

    #[test]
    fn now_and_hz() {
        let mut s = TimerSrv;
        let t0 = ok(s.handle(req(OP_NOW_NS, 0)));
        let t1 = ok(s.handle(req(OP_NOW_NS, 0)));
        assert!(t1 >= t0);
        assert!(t0 > 0);
        let ms = ok(s.handle(req(OP_NOW_MS, 0)));
        assert!(ms > 0 && ms <= t1 / 1_000_000 + 1);
        assert_eq!(ok(s.handle(req(OP_HZ, 0))), 100);
    }

    #[test]
    fn sleep_waits_for_deadline() {
        let mut s = TimerSrv;
        let before = ok(s.handle(req(OP_NOW_NS, 0)));
        assert_eq!(ok(s.handle(req(OP_SLEEP_MS, 2))), 0);
        let after = ok(s.handle(req(OP_NOW_NS, 0)));
        assert!(after.saturating_sub(before) >= 1_000_000, "slept too little: {after} - {before}");
    }

    #[test]
    fn unknown_op_is_enosys() {
        let mut s = TimerSrv;
        match s.handle(req(77, 0)) {
            session::Action::Reply(r) => { assert!(r.is_err()); assert_eq!(r.errno(), easy_svc::errno::ENOSYS); }
            _ => panic!(),
        }
    }
}
