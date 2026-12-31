//! virtio-serial — ring-3 console/serial port server built on virtio-core.
//!
//! Device type 3 (virtio-console). Per virtio spec the device exposes a
//! control queue and (when multiport) one or more port queues; `virtio-core`'s
//! `serial_dev` handles the control protocol (DEVICE_READY/ADD/PORT_READY/
//! PORT_OPEN/PORT_NAME) and makes the named port the active port.
//!
//! RPC (easy-svc session protocol):
//!   OP_INFO (0x50): -> port id (or -1 when not ready)
//!   OP_POLL (0x51): control+port poll -> available bytes on the active port
//!   OP_READ (0x52): arg = max bytes, extra cap 0 = buffer VA -> bytes read
//!   OP_WRITE(0x53): arg = length, extra cap 0 = buffer VA -> bytes written
//!   OP_OPEN (0x54): poll control until the port is ready -> port id / -1
//!
//! Capabilities: startup cap[0] = MMIO VA, cap[1] = DMA arena, cap[2] = ep,
//! cap[3] = Reply object (same convention as the other virtio servers).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_INFO: u32 = 0x50;
const OP_POLL: u32 = 0x51;
const OP_READ: u32 = 0x52;
const OP_WRITE: u32 = 0x53;
const OP_OPEN: u32 = 0x54;

struct SerialSrv;

impl Server for SerialSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_INFO => {
                    let port = virtio_core::serial_dev::virtio_serial_port();
                    if port < 0 { Err(errno::ENOENT) } else { Ok(port as u64) }
                }
                OP_POLL => {
                    virtio_core::serial_dev::virtio_serial_poll_control();
                    virtio_core::serial_dev::virtio_serial_poll();
                    Ok(virtio_core::serial_dev::virtio_serial_avail().max(0) as u64)
                }
                OP_OPEN => {
                    let mut tries = 0u32;
                    loop {
                        let rc = virtio_core::serial_dev::virtio_serial_poll_control();
                        if rc == 1 {
                            let port = virtio_core::serial_dev::virtio_serial_port();
                            if port >= 0 { break Ok(port as u64); }
                        }
                        tries += 1;
                        if tries >= 1000 { break Err(errno::EIO); }
                    }
                }
                OP_READ => {
                    let len = req.arg as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        virtio_core::serial_dev::virtio_serial_poll();
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| virtio_core::serial_dev::virtio_serial_read(va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_WRITE => {
                    let len = req.arg as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| virtio_core::serial_dev::virtio_serial_write(va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(3);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::serial_dev::virtio_serial_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-seriald] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-seriald] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::serial_dev::virtio_serial_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-seriald] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-seriald] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, SerialSrv)
}

e::easy_entry!(main);

