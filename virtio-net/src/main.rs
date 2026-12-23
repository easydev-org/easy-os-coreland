//! virtio-net — ring-3 network device server built on the external virtio-core.
//!
//! Exposes raw Ethernet frames over the session protocol:
//!   OP_INFO (0x10): -> mac[0..6] packed into the reply word (low 48 bits)
//!   OP_TX   (0x11): arg = length, extra cap 0 = mapped frame VA (with the
//!                   12-byte virtio-net header already reserved) -> 0
//!   OP_RX   (0x12): arg = max length, extra cap 0 = mapped frame VA
//!                   -> bytes received (0 = none pending)
//! Polling only; higher layers (netstack) run a timer/notification loop.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_INFO: u32 = 0x10;
const OP_TX: u32 = 0x11;
const OP_RX: u32 = 0x12;

struct NetSrv;

impl Server for NetSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_INFO => {
                    let mut mac = [0u8; 6];
                    let _ = virtio_core::net_dev::virtio_net_mac(mac.as_mut_ptr());
                    let mut w = 0u64;
                    for i in 0..6 { w |= (mac[i] as u64) << (i * 8); }
                    Ok(w)
                }
                OP_TX => {
                    let len = req.arg as usize;
                    let va = req.cap(0) as *const u8;
                    if va.is_null() || len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let rc = virtio_core::net_dev::virtio_net_tx(va, len);
                        if rc >= 0 { Ok(rc as u64) } else { Err(easy_svc::errno::EIO) }
                    }
                }
                OP_RX => {
                    let len = req.arg as usize;
                    let va = req.cap(0) as *mut u8;
                    if va.is_null() || len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let rc = virtio_core::net_dev::virtio_net_rx(va, len);
                        if rc >= 0 { Ok(rc as u64) } else { Err(easy_svc::errno::EIO) }
                    }
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    unsafe {
        let base = easy_virtio::init();
        if base == 0 { e::console_write(b"[virtio-net] no mmio window\n"); e::exit(1); }
        if virtio_core::net_dev::virtio_net_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-net] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-net] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, NetSrv)
}


