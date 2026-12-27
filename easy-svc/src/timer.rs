//! Typed client for the coreland `timer` service (`IF_TIMER`).
//!
//! A downstream service obtains the `timer` endpoint from its startup page and
//! calls the safe methods below; no raw `ipc::call` / MR words are needed.
//!
//! ```ignore
//! use easyrt::safe::Endpoint;
//! use easy_svc::timer::TimerClient;
//!
//! let ep = Endpoint::from_slot(startup::cap_slot(3).unwrap()).unwrap();
//! let mut timer = TimerClient::new(ep);
//! let ns = timer.now_ns().unwrap();
//! ```

use crate::session::Reply;
use easyrt::safe::Endpoint;

/// Timer service opcodes (match `timer/src/lib.rs`).
pub const OP_NOW_NS: u32 = 1;
pub const OP_NOW_MS: u32 = 2;
pub const OP_SLEEP_MS: u32 = 3;
pub const OP_HZ: u32 = 4;

/// Typed client over a `timer` endpoint capability.
pub struct TimerClient {
    ep: Endpoint,
}

impl TimerClient {
    /// Wrap an endpoint capability granted as `IF_TIMER`.
    pub fn new(ep: Endpoint) -> TimerClient {
        TimerClient { ep }
    }

    fn call(&self, op: u32, arg: u64) -> Result<u64, u32> {
        let m = self.ep.call(op as u64, &[arg]);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Monotonic time in nanoseconds.
    pub fn now_ns(&self) -> Result<u64, u32> { self.call(OP_NOW_NS, 0) }

    /// Monotonic time in milliseconds.
    pub fn now_ms(&self) -> Result<u64, u32> { self.call(OP_NOW_MS, 0) }

    /// Timer tick rate in Hz.
    pub fn hz(&self) -> Result<u64, u32> { self.call(OP_HZ, 0) }

    /// Busy-wait `ms` milliseconds via the timer server.
    pub fn sleep_ms(&self, ms: u32) -> Result<(), u32> {
        self.call(OP_SLEEP_MS, ms as u64).map(|_| ())
    }
}
