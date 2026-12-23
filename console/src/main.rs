//! console — the shared console output service.
//!
//! Serialises writes from all services to the debug console (seL4
//! DebugPutChar) and provides input-free, newline-terminated records:
//!   OP_WRITE (1): word0 = byte offset in the caller data frame,
//!                 word1 = length, extra cap 0 = mapped data frame
//!                 -> reply bytes written
//!   OP_PUTSTR (2): inline words as bytes (<= 32 bytes)
//!   OP_FLUSH (3): -> 0
//! It also logs the last record length so tests can observe the console.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

const OP_WRITE: u32 = 1;
const OP_PUTSTR: u32 = 2;
const OP_FLUSH: u32 = 3;

struct ConsoleSrv;

impl Server for ConsoleSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_WRITE => {
                    let base = req.cap(0) as *const u8;
                    let off = req.word(0) as usize;
                    let len = req.word(1) as usize;
                    if base.is_null() || len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let s = core::slice::from_raw_parts(base.add(off), len);
                        e::console_write(s);
                        Ok(len as u64)
                    }
                }
                OP_PUTSTR => {
                    let n = req.word(1).min(4) as usize;
                    let mut buf = [0u8; 32];
                    let mut k = 0usize;
                    for i in 0..n {
                        let w = req.word(2 + i).to_le_bytes();
                        for j in 0..8 { buf[k] = w[j]; k += 1; }
                    }
                    e::console_write(&buf[..k]);
                    Ok(k as u64)
                }
                OP_FLUSH => Ok(0),
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[console] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, ConsoleSrv)
}


#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
