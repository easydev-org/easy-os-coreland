//! virtio-blk — ring-3 block driver server built on the external virtio-core.
//!
//! The virtio protocol and queue logic lives in `virtio-core` (easy-vm-virtio);
//! this server only adapts it to easyos through `easy-virtio` and exposes a
//! block RPC:
//!   READ  (0x01): arg = sector, word1 = byte count, extra cap = data frame VA
//!   WRITE (0x02): same
//!   FLUSH (0x03)
//!   INFO  (0x04): -> capacity | block_size<<48
//! A non-zero extra cap is the virtual address of a caller-owned data frame
//! mapped read/write into this server's VSpace (shared memory, zero-copy).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_READ: u32 = 0x01;
const OP_WRITE: u32 = 0x02;
const OP_FLUSH: u32 = 0x03;
const OP_INFO: u32 = 0x04;

struct BlkSrv;

impl Server for BlkSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_READ | OP_WRITE => {
                    let sector = req.word(0);
                    let len = req.word(1) as usize;
                    if len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let write = req.op == OP_WRITE;
                        let rc = easy_svc::ipc::with_recv_frame(&req, !write, |va| {
                            if req.op == OP_READ {
                                virtio_core::blk_dev::virtio_blk_read(sector, va, len)
                            } else {
                                virtio_core::blk_dev::virtio_blk_write(sector, va, len)
                            }
                        });
                        // virtio_blk_read/write return the byte count
                        // transferred (== len on success), negative on error.
                        match rc {
                            Some(n) if n == len as i32 => Ok(len as u64),
                            Some(_) => Err(easy_svc::errno::EIO),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_FLUSH => {
                    if virtio_core::blk_dev::virtio_blk_flush() == 0 { Ok(0) } else { Err(easy_svc::errno::EIO) }
                }
                OP_INFO => {
                    let cap = virtio_core::blk_dev::virtio_blk_capacity();
                    let bs = virtio_core::blk_dev::virtio_blk_block_size() as u64;
                    Ok(cap | (bs << 48))
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(2);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::blk_dev::virtio_blk_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-blkd] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-blkd] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::blk_dev::virtio_blk_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-blkd] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-blkd] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, BlkSrv)
}

e::easy_entry!(main);
