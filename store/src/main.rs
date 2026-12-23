//! store — ring-3 persistent store + boot generation server process.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{ipc, startup};

use store::StoreServer;

const DEV_VA: u64 = 0x7000_4000_0000;

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        let frame = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || rep == 0 || frame == 0 {
            e::console_write(b"[store] missing caps\n");
            e::exit(1);
        }
        if e::frame_map(frame, e::SELF_VSPACE, DEV_VA, e::CAP_READ_WRITE, 0).is_err() {
            e::console_write(b"[store] map device frame failed\n");
            e::exit(1);
        }
        // The device frame size is declared by the manifest (BootDisk bits 21 = 2 MiB).
        let mut srv = match StoreServer::new(DEV_VA as *mut u8, 2 << 20) {
            Some(s) => s,
            None => { e::console_write(b"[store] init failed\n"); e::exit(1); }
        };
        let mut words = [0u64; 120];
        let mut reply = [0u64; 120];
        loop {
            ipc::set_recv_slot(e::SELF_CNODE, 128, e::ROOT_DEPTH as u64);
            let _ = e::recv_with_badge(ep, rep);
            let (info, n) = e::ipc_get_msg(&mut words);
            let _ = n;
            let op = e::mi_label(info) as u32;
            let nwords = e::mi_length(info) as usize;
            let rlen = srv.dispatch(op, &words[..nwords.min(120)], &mut reply);
            let info2 = e::mi_new(0, 0, 0, rlen as u64);
            e::reply_send(rep, info2, &reply[..rlen], &[]);
        }
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[store] panic\n");
    e::exit(127)
}
