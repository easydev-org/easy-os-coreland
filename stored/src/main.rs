//! store — ring-3 persistent store + boot generation server process.
//!
//! Owns the shared virtio-blk device (device untyped selected by virtio
//! DeviceID, plus a DMA arena Frame) and serves the persistent three-region
//! disk (boot A/B generations, content-addressed store, data) over the
//! generation/store wire protocol.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{ipc, startup};

use stored::StoreServer;

fn main() -> ! {
    unsafe {
        // Startup caps (see store/service.rs):
        //   [0] virtio-blk device untyped/frame (DeviceID 2)
        //   [1] DMA arena Frame
        //   [2] request Endpoint, [3] Reply object
        // STORE_FRAME_SLOT (129) owns the cached OP_GET_FRAME Frame cap; keep
        // the dynamic slot allocator (and easy_virtio's DMA Frame caps) from
        // ever handing it out.
        easy_svc::caps::bump_slot_allocator(stored::STORE_FRAME_SLOT + 1);
        let base = easy_virtio::init(2);
        let (ep, rep) = match easy_virtio::server_caps() {
            Some(v) => v,
            None => { e::console_write(b"[stored] missing caps\n"); e::exit(1); }
        };
        let _ = startup::cap_slot(0);
        let init_rc = if base == 0 {
            match easy_virtio::bars() {
                Some(bars) => virtio_core::blk_dev::virtio_blk_init_pci(easy_virtio::hal(), &bars),
                None => { e::console_write(b"[stored] no virtio-blk window\n"); e::exit(1); }
            }
        } else {
            virtio_core::blk_dev::virtio_blk_init(easy_virtio::hal(), base as usize)
        };
        if init_rc != 0 {
            e::console_write(b"[stored] virtio-blk init failed\n");
            e::exit(1);
        }
        let mut dev = match easy_virtio::VirtioBlk::from_inited() {
            Some(v) => v,
            None => { e::console_write(b"[stored] virtio-blk unavailable\n"); e::exit(1); }
        };
        let mut srv = match StoreServer::from_dev(&mut dev) {
            Some(s) => s,
            None => { e::console_write(b"[stored] init failed\n"); e::exit(1); }
        };
        let mut words = [0u64; 120];
        let mut reply = [0u64; 120];
        loop {
            ipc::set_recv_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
            let _ = e::recv_with_badge(ep, rep);
            let (info, n) = e::ipc_get_msg(&mut words);
            let _ = n;
            let op = e::mi_label(info) as u32;
            let nwords = e::mi_length(info) as usize;
            let rlen = srv.dispatch(op, &words[..nwords.min(120)], &mut reply);
            let info2 = e::mi_new(0, 0, 0, rlen as u64);
            e::reply_send(rep, info2, &reply[..rlen], &[]);
            // A Frame cap delivered with the request (OP_GET_FRAME) is moved
            // by the handler into the cached mapping slot (STORE_FRAME_SLOT),
            // leaving RECV_SLOT empty. Only release whatever a request left
            // behind on an error path (e.g. invalid length / non-Frame cap).
            if easy_svc::caps::slot_occupied(easy_svc::ipc::RECV_SLOT) {
                easy_svc::session::release_recv_slot();
            }
        }
    }
}

e::easy_entry!(main);

