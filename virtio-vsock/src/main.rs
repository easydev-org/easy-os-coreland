//! virtio-vsock — ring-3 host/guest socket device server on virtio-core
//! (`vsock_dev`). Device type 19.
//!
//! RPC:
//!   OP_CID    (0x60): -> guest CID
//!   OP_STATE  (0x61): -> device state
//!   OP_CONNECT(0x62): arg = port, word1 = local_port -> 0 on success
//!   OP_LISTEN (0x63): arg = port -> 0
//!   OP_POLL   (0x64): -> connection state
//!   OP_SEND   (0x65): arg = len, cap0 = buffer VA -> bytes sent
//!   OP_RECV   (0x66): arg = cap, cap0 = buffer VA -> bytes received
//!   OP_WAIT   (0x67): arg = timeout_us -> 0
//!   OP_SHUTDOWN (0x68): -> 0

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_CID: u32 = 0x60;
const OP_STATE: u32 = 0x61;
const OP_CONNECT: u32 = 0x62;
const OP_LISTEN: u32 = 0x63;
const OP_POLL: u32 = 0x64;
const OP_SEND: u32 = 0x65;
const OP_RECV: u32 = 0x66;
const OP_WAIT: u32 = 0x67;
const OP_SHUTDOWN: u32 = 0x68;

struct VsockSrv;

impl Server for VsockSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_CID => Ok(virtio_core::vsock_dev::virtio_vsock_guest_cid()),
                OP_STATE => Ok(virtio_core::vsock_dev::virtio_vsock_state() as u64),
                OP_CONNECT => {
                    let rc = virtio_core::vsock_dev::virtio_vsock_connect(req.arg, req.word(1) as u32);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_LISTEN => {
                    let rc = virtio_core::vsock_dev::virtio_vsock_listen(req.arg);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_POLL => {
                    let rc = virtio_core::vsock_dev::virtio_vsock_poll();
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_SEND => {
                    let len = req.arg as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| virtio_core::vsock_dev::virtio_vsock_send(va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_RECV => {
                    let cap = req.arg as usize;
                    if cap == 0 { Err(errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| virtio_core::vsock_dev::virtio_vsock_recv(va, cap)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_WAIT => {
                    let rc = virtio_core::vsock_dev::virtio_vsock_wait(req.arg);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_SHUTDOWN => {
                    virtio_core::vsock_dev::virtio_vsock_shutdown_stream();
                    Ok(0)
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(19);
        if base == 0 { e::console_write(b"[virtio-vsock] no mmio window\n"); e::exit(1); }
        if virtio_core::vsock_dev::virtio_vsock_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-vsock] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-vsock] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, VsockSrv)
}

e::easy_entry!(main);

