//! virtio-input — ring-3 input device server built on the external virtio-core.
//!
//!   OP_INFO (0x30): -> devids (vendor | product<<16)
//!   OP_READ (0x31): -> 8-byte input event packed into the reply word
//!                    (type<<56 | code<<32 | value low 24 bits)
//!   OP_WAIT (0x32): arg = timeout_us -> same as OP_READ (0 = no event)

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_INFO: u32 = 0x30;
const OP_READ: u32 = 0x31;
const OP_WAIT: u32 = 0x32;
/// P2-3 input routing: subscribe / unsubscribe / focus (multi-client).
const OP_SUBSCRIBE: u32 = 0x33;
const OP_UNSUBSCRIBE: u32 = 0x34;
const OP_SET_FOCUS: u32 = 0x35;
const OP_GET_FOCUS: u32 = 0x36;

struct InputSrv {
    /// Client badge -> subscribed; one client holds the input focus.
    router: easy_svc::input::InputRouter,
}

impl InputSrv {
    const fn new() -> InputSrv { InputSrv { router: easy_svc::input::InputRouter::new() } }
}

impl Server for InputSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_SUBSCRIBE => {
                    let b = req.word(0);
                    if self.router.subscribe(b) { Ok(0) } else { Err(easy_svc::errno::ENOSPC) }
                }
                OP_UNSUBSCRIBE => {
                    let b = req.word(0);
                    if self.router.unsubscribe(b) { Ok(0) } else { Err(easy_svc::errno::ENOENT) }
                }
                OP_SET_FOCUS => {
                    let b = req.word(0);
                    match self.router.set_focus(b) { Some(_) => Ok(0), None => Err(easy_svc::errno::EINVAL) }
                }
                OP_GET_FOCUS => Ok(self.router.focus()),
                OP_INFO => {
                    let mut ids = [0u32; 2];
                    let _ = virtio_core::input_dev::virtio_input_devids(ids.as_mut_ptr() as *mut _);
                    Ok((ids[0] as u64) | ((ids[1] as u64) << 16))
                }
                OP_READ | OP_WAIT => {
                    let mut ev = [0u8; 8];
                    let rc = if req.op == OP_WAIT {
                        virtio_core::input_dev::virtio_input_wait(ev.as_mut_ptr(), req.arg)
                    } else {
                        virtio_core::input_dev::virtio_input_read(ev.as_mut_ptr())
                    };
                    if rc <= 0 { Ok(0) }
                    else {
                        let w = u64::from_le_bytes(ev);
                        Ok(w)
                    }
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(18);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::input_dev::virtio_input_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-inputd] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-inputd] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::input_dev::virtio_input_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-inputd] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-inputd] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, InputSrv::new())
}

e::easy_entry!(main);
