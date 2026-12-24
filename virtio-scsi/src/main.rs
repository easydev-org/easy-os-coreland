//! virtio-scsi — ring-3 SCSI disk server built on virtio-core (`scsi_dev`).
//!
//! Device type 8. Exposes the same block-style RPC as `virtio-blk` so storage
//! clients (`vfsd`/`fs-minix`) can use either disk transport transparently:
//!   OP_READ  (0x01): arg = LBA, word1 = byte count, cap0 = buffer VA
//!   OP_WRITE (0x02): same
//!   OP_FLUSH (0x03)
//!   OP_INFO  (0x04): -> max_sectors | block_len<<32
//!   OP_READ10/WRITE10 use the scsi_dev helpers with sector-count granularity.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_READ: u32 = 0x01;
const OP_WRITE: u32 = 0x02;
const OP_FLUSH: u32 = 0x03;
const OP_INFO: u32 = 0x04;

struct ScsiSrv;

impl Server for ScsiSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_READ => {
                    let lba = req.arg;
                    let len = req.word(1) as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        let blocks = ((len + 511) / 512) as u16;
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| virtio_core::scsi_dev::virtio_scsi_read10(lba, blocks, va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_WRITE => {
                    let lba = req.arg;
                    let len = req.word(1) as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        let blocks = ((len + 511) / 512) as u16;
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| virtio_core::scsi_dev::virtio_scsi_write10(lba, blocks, va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_FLUSH => {
                    if virtio_core::scsi_dev::virtio_scsi_sync_cache() >= 0 { Ok(0) } else { Err(errno::EIO) }
                }
                OP_INFO => {
                    let max = virtio_core::scsi_dev::virtio_scsi_max_sectors() as u64;
                    let mut last = 0u32;
                    let mut blen = 0u32;
                    let rc = virtio_core::scsi_dev::virtio_scsi_read_capacity(&mut last, &mut blen);
                    if rc < 0 { Err(errno::EIO) } else { Ok(max | ((blen as u64) << 32)) }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(8);
        if base == 0 { e::console_write(b"[virtio-scsi] no mmio window\n"); e::exit(1); }
        if virtio_core::scsi_dev::virtio_scsi_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-scsi] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-scsi] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, ScsiSrv)
}

e::easy_entry!(main);

