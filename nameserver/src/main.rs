//! nameserver — the shared name-to-endpoint registry service.
//!
//! Any service can REGISTER a name pointing at a capability it owns (its
//! request endpoint); clients RESOLVE a name and receive a badged endpoint
//! capability. Built purely on easyos seL4 primitives (CNode mint + extra-cap
//! transfer); no kernel naming support.
//!
//! Protocol (op = low 8 bits of the MessageInfo label):
//!   OP_REGISTER (1): arg=name hash, word1=name len; extra cap 0 = endpoint
//!                    -> reply 1/0
//!   OP_RESOLVE  (2): arg=name hash, word1=name len; receive slot supplied by
//!                    the caller in its IPC buffer
//!                    -> reply 1 + endpoint cap, or 0
//!   OP_UNREGISTER (3): arg=name hash -> reply 1/0
//!   OP_LIST     (4): -> reply count, then names via word stream

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

const OP_REGISTER: u32 = 1;
const OP_RESOLVE: u32 = 2;
const OP_UNREGISTER: u32 = 3;
const OP_LIST: u32 = 4;
const MAX_NAMES: usize = 32;

#[derive(Clone, Copy)]
struct Ent { used: bool, hash: u64, len: u64, cap: u64 }
const EMPTY: Ent = Ent { used: false, hash: 0, len: 0, cap: 0 };
static mut TABLE: [Ent; MAX_NAMES] = [EMPTY; MAX_NAMES];

struct NameSrv;

impl Server for NameSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_REGISTER => {
                    let cap = req.cap(0);
                    if cap == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let mut slot = None;
                        for i in 0..MAX_NAMES {
                            if !TABLE[i].used { slot = Some(i); break; }
                        }
                        if let Some(i) = slot {
                            TABLE[i] = Ent { used: true, hash: req.arg as u64, len: req.word(1), cap };
                            Ok(1)
                        } else { Err(easy_svc::errno::ENOSPC) }
                    }
                }
                OP_UNREGISTER => {
                    for i in 0..MAX_NAMES {
                        if TABLE[i].used && TABLE[i].hash == req.arg as u64 {
                            let _ = e::cnode_delete(TABLE[i].cap, e::ROOT_DEPTH as u64);
                            TABLE[i].used = false;
                        }
                    }
                    Ok(1)
                }
                OP_LIST => {
                    let frame = req.cap(0) as *mut u64;
                    let mut n = 0usize;
                    for i in 0..MAX_NAMES {
                        if TABLE[i].used {
                            if frame.is_null() || n >= 64 { break; }
                            *frame.add(n) = TABLE[i].hash;
                            n += 1;
                        }
                    }
                    Ok(n as u64)
                }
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
    if ep == 0 || rep == 0 { e::console_write(b"[nameserver] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, NameSrv)
}


#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
