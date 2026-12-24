//! store — ring-3 persistent store + boot generation server process.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{ipc, startup};

use store::StoreServer;

const DEV_VA: u64 = 0x7000_4000_0000;

/// Read `STORE_DISK_BITS=<n>` from the startup env (written by the manifest
/// from `store/service.ncl`'s `disk_bits`); fallback 21 (2 MiB).
fn disk_bits() -> u64 {
    let mut buf = [0u8; 64];
    for i in 0..8 {
        let n = easy_svc::startup::env(i, &mut buf);
        if n == 0 { break; }
        if let Some(rest) = buf[..n].strip_prefix(b"STORE_DISK_BITS=") {
            let mut v: u64 = 0;
            let mut any = false;
            for &c in rest {
                if c.is_ascii_digit() {
                    v = v.saturating_mul(10).saturating_add((c - b'0') as u64);
                    any = true;
                }
            }
            if any && (12..=30).contains(&v) { return v; }
        }
    }
    21
}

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
        // The device frame size follows the declared BootDisk bits (env from
        // `service.ncl`), not a hardcoded constant.
        let bits = disk_bits();
        let mut srv = match StoreServer::new(DEV_VA as *mut u8, 1usize << bits) {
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
