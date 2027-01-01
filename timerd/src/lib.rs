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

/// Monotonic nanoseconds. D (seL4-style): the kernel provides no clock page;
/// user space reads the hardware counter directly and converts with the
/// platform frequency (`easyrt::clock`). On base-linux the host clock is used.
#[inline]
fn clk(_word: usize) -> u64 {
    e::clock::now_ns()
}

pub struct TimerSrv {
    /// easyos P1-2: kernel one-shot Notification timer used for blocking
    /// sleeps (no yield-poll loop; one Wait wakes at the deadline).
    timer: Option<easy_svc::timer::NotificationTimer>,
}

impl TimerSrv {
    pub fn new() -> TimerSrv { TimerSrv { timer: None } }

    /// Block until `ms` milliseconds elapsed. Uses the kernel notification
    /// timer when the extension is available (the Notification is created
    /// lazily from the service's untyped); falls back to the yield loop when
    /// no untyped exists (host unit tests / strict kernels).
    fn sleep_ms(&mut self, ms: u32) -> Result<u64, u32> {
        if ms == 0 { return Ok(0); }
        // Host unit tests (base-linux) have no seL4 untyped/BootInfo: use the
        // portable clock + yield fallback there.
        #[cfg(target_os = "linux")]
        {
            let deadline = clk(7).saturating_add(ms as u64 * 1_000_000);
            while clk(7) < deadline { unsafe { e::yield_now(); } }
            return Ok(0);
        }
        #[cfg(not(target_os = "linux"))]
        if self.timer.is_none() {
            match easy_svc::timer::NotificationTimer::new() {
                Ok(t) => { self.timer = Some(t); }
                Err(_) => {
                    let deadline = clk(7).saturating_add(ms as u64 * 1_000_000);
                    while clk(7) < deadline { unsafe { e::yield_now(); } }
                    return Ok(0);
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let t = self.timer.as_ref().unwrap();
            // Arm the one-shot notification timer and wait for it. Guard the
            // wait with the wall clock: the notification timer can race with a
            // core migration on SMP (the arm is programmed on the calling core
            // only), and a lost wakeup must not wedge the timer server — after
            // the deadline + a small grace margin the sleep completes anyway.
            let deadline = clk(7).saturating_add(ms as u64 * 1_000_000);
            let rc = t.arm(ms as u64 * 1000);
            if rc == 0 {
                let grace = 2_000_000u64; // 2 ms
                loop {
                    let inf = unsafe { e::nb_wait(t.slot()) };
                    if inf != 0 { break; }
                    if clk(7) >= deadline.saturating_add(grace) { break; }
                    unsafe { e::yield_now(); }
                }
                t.cancel();
            } else {
                // The kernel extension may be absent (strict seL4 build): fall
                // back to the portable clock + yield loop.
                while clk(7) < deadline { unsafe { e::yield_now(); } }
            }
            return Ok(0);
        }
    }
}

impl Server for TimerSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            OP_NOW_NS => Ok(clk(7)),
            OP_NOW_MS => Ok(clk(7) / 1_000_000),
            OP_HZ => Ok(100),
            OP_SLEEP_MS => self.sleep_ms(req.arg),
            _ => Err(easy_svc::errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

pub fn run() -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[timerd] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, TimerSrv::new())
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
        let mut s = TimerSrv::new();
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
        let mut s = TimerSrv::new();
        let before = ok(s.handle(req(OP_NOW_NS, 0)));
        assert_eq!(ok(s.handle(req(OP_SLEEP_MS, 2))), 0);
        let after = ok(s.handle(req(OP_NOW_NS, 0)));
        assert!(after.saturating_sub(before) >= 1_000_000, "slept too little: {after} - {before}");
    }

    #[test]
    fn unknown_op_is_enosys() {
        let mut s = TimerSrv::new();
        match s.handle(req(77, 0)) {
            session::Action::Reply(r) => { assert!(r.is_err()); assert_eq!(r.errno(), easy_svc::errno::ENOSYS); }
            _ => panic!(),
        }
    }
}
