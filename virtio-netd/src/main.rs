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

static mut HAVE_DEV: bool = false;
struct NetSrv;

impl Server for NetSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            if !HAVE_DEV {
                return session::Action::Reply(session::reply_result(match req.op {
                    OP_INFO => Ok(0),
                    OP_TX => Err(easy_svc::errno::EIO),
                    OP_RX => Ok(0),
                    _ => Err(easy_svc::errno::ENOSYS),
                }));
            }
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
                    if len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| virtio_core::net_dev::virtio_net_tx(va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(easy_svc::errno::EIO),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_RX => {
                    let len = req.arg as usize;
                    if len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| virtio_core::net_dev::virtio_net_rx(va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(easy_svc::errno::EIO),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    // The raw-frame device is optional: a host/regression instance without a
    // NIC still serves the endpoint (MAC 0, TX/RX return EIO), so services
    // that only need netstack policy can run in the same manifest.
    let mut have_dev = false;
    unsafe {
        let base = easy_virtio::init(1);
        let ok = if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                virtio_core::net_dev::virtio_net_init_pci(easy_virtio::hal(), &bars) == 0
            } else { false }
        } else {
            virtio_core::net_dev::virtio_net_init(easy_virtio::hal(), base as usize) == 0
        };
        if ok { have_dev = true; } else {
            e::console_write(b"[virtio-netd] no device (policy-only mode)\n");
        }
    }
    unsafe { HAVE_DEV = have_dev; }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-netd] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, NetSrv)
}

e::easy_entry!(main);
