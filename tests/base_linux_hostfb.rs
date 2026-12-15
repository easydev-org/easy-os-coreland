//! hostfb_rs — base-linux HOST-FRAMEBUFFER display sink. Stands in for the virtio-gpu
//! driver: instead of programming virtio-gpu MMIO and scanning out, it maps the shared
//! framebuffer region, waits on the "display-notif" the compositor signals after a
//! commit, and PRESENTS the composed frame to the HOST by writing it to a host file
//! (a real display sink stand-in). This proves the composited frame reached the
//! display side with NO VM / NO virtio.
//!
//! Ifaces (preset=gpu minus the virtio device): framebuffer-rw + display-notif-recv.
//! On the microkernel the compositor notifies display-notif-send; init grants us the
//! RECV end under the same name ("display-notif-send" the compositor uses / we look up
//! as our recv). We resolve: framebuffer region by kind; the display notification by
//! name.

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

const UP: u64 = 0xB801;
const PRESENTED: u64 = 0xB802;
const BAD: u64 = 0xB8AD;
const PRESENT_FAIL: u64 = 0xB8AE;

include!("hostfb_path.rs"); // const HOSTFB_PATH: &[u8]  (host file to "scan out" into)

fn main() -> ! {
    e::log(UP);
    // The framebuffer region (init mints it; granted as framebuffer-rw => first REGION).
    let fb = match e::find_region() {
        Some(s) => s, None => { e::log(BAD | (1 << 16)); e::exit(1) }
    };
    let base = match e::region_map(fb) {
        Some(v) => v, None => { e::log(BAD | (2 << 16)); e::exit(1) }
    };
    let pages = e::region_pages(fb);
    // Display-ready notification: the compositor signals display-notif-send; we hold RECV.
    let notif = e::cap_slot_named(e::CAP_NOTIFICATION, b"display-notif-send");

    // Open the host framebuffer file (device stand-in) for the "scanout".
    let mut pbuf = [0u8; 256];
    let n = HOSTFB_PATH.len().min(255);
    pbuf[..n].copy_from_slice(&HOSTFB_PATH[..n]); pbuf[n] = 0;
    let fd = linux::host_open(&pbuf[..n + 1], true);

    let mut frames = 0u64;
    loop {
        // Block for a page-flip notification from the compositor (bounded by sleeps
        // so a missing notif doesn't wedge the process forever).
        if let Some(ns) = notif {
            let _ = e::wait_notify(ns);
        } else {
            e::sleep(50);
        }
        // "Scan out": write the whole composed framebuffer to the host sink file.
        // PRESENTED is logged ONLY when the bytes actually hit the host file, so a
        // failed open/write can never masquerade as a successful present.
        let mut presented = false;
        if let Some(fd) = fd {
            let bytes = e::slice_at(base, (pages as usize) * 4096);
            let n = linux::host_pwrite(fd, bytes, 0);
            presented = n == bytes.len();
        }
        if !presented {
            e::log(PRESENT_FAIL | (frames & 0xffff));
        }
        frames += 1;
        if presented && frames <= 4 { e::log(PRESENTED | ((frames & 0xffff) << 16)); }
    }
}

e::easy_entry!(main);
