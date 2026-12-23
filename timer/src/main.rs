//! timer — the shared monotonic clock / sleep service.
//!
//! Providers of time (read-only clock page at the arch CLOCK_VA, an internal
//! kernel optimisation) and sleeping (Yield loop until the clock advances) for
//! services that may not have a timer capability:
//!   OP_NOW_NS  (1): -> nanoseconds since boot
//!   OP_NOW_MS  (2): -> milliseconds since boot
//!   OP_SLEEP_MS(3): arg = milliseconds -> 0 after the deadline passed
//!   OP_HZ      (4): -> timer frequency (Hz)

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

const OP_NOW_NS: u32 = 1;
const OP_NOW_MS: u32 = 2;
const OP_SLEEP_MS: u32 = 3;
const OP_HZ: u32 = 4;

#[cfg(target_arch = "riscv64")]
const CLOCK_VA: u64 = 0x23_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CLOCK_VA: u64 = 0x80_2000_0000;

fn clock_word(word: usize) -> u64 {
    unsafe { core::ptr::read_volatile((CLOCK_VA as usize + word * 8) as *const u64) }
}

struct TimerSrv;

impl Server for TimerSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            OP_NOW_NS => Ok(clock_word(7)),
            OP_NOW_MS => Ok(clock_word(3)),
            OP_HZ => Ok(clock_word(2)),
            OP_SLEEP_MS => {
                let ms = req.arg as u64;
                let start = clock_word(3);
                let deadline = start.saturating_add(ms);
                while clock_word(3) < deadline { unsafe { e::yield_now(); } }
                Ok(0)
            }
            _ => Err(easy_svc::errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[timer] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, TimerSrv)
}


#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
