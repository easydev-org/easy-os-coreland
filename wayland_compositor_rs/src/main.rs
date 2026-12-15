//! Wayland compositor server (ring 3, no_std, safe Rust).
//!
//! A real Wayland server process that runs the transport-agnostic compositor
//! core (`wayland::session::Session`) over easyos's capability IPC. The generic
//! serve loop and the protocol/composition logic are shared with the Linux host
//! compositor (see `wayland::transport::serve_step` and
//! `wayland/examples/linux_compositor.rs`); only the `EasyTransport` below is
//! easyos-specific: it reads request words from an Endpoint capability.

#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;
use wayland::compositor::Framebuffer;
use wayland::session::{OutEvent, Session};

// Capability layout granted by the kernel:
//   EP 100      client connection (RECV)
//   FB_SLOT     shared REGION: scanout framebuffer (READ|WRITE), FB_W*FB_H*4
//               bytes — the SAME region the virtio-gpu driver scans out.
const FB_SLOT: usize = 1;
// Notification (SEND) to signal the GPU/display driver that a new frame is ready.
const FB_NOTIF_SLOT: usize = 2;
const INPUT_EVENT_SLOT: usize = 4; // shared input-event ring from the input driver
const INPUT_NOTIF_SLOT: usize = 5; // Notification (RECV): "input event ready"
const FB_W: i32 = 1920;
const FB_H: i32 = 1080;

const UP: u64 = 0xA000;
const COMMITTED: u64 = 0xA001;
const ERR: u64 = 0xA0FF;

#[allow(unsafe_code)] // scoped: only the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! { server_main() }

fn server_main() -> ! {
    e::log(UP);
    let fbslot = e::find_region().unwrap_or(FB_SLOT);
    let fbbase = match e::region_map(fbslot) {
        Some(v) => v,
        None => { e::log(ERR); e::exit(1); }
    };
    // The kernel guarantees FB_SLOT maps a region of >= FB_W*FB_H*4 bytes.
    let px: &mut [u32] = e::u32_slice_at_mut(fbbase, (FB_W * FB_H) as usize);
    let fb = match Framebuffer::new(FB_W, FB_H, FB_W, px) {
        Some(fb) => fb,
        None => { e::log(ERR); e::exit(1); }
    };
    let mut sess = Session::new(fb);
    // Stand-in for the client's wl_shm buffer contents: a gradient. A full impl
    // would read these bytes from the client's mapped shm region capability.
    sess.paint_test_pattern(FB_W as usize, FB_H as usize);
    let mut acc = [0u8; 256];
    let mut acc_len = 0usize;
    let mut on_event = |ev: &OutEvent| match ev {
        OutEvent::Frame { counter, hash } => {
            e::log(COMMITTED | (counter << 16));
            e::log(0xA002 | (hash << 16));
            // Wake the display driver: a new frame is ready to scan out.
            e::notify_bits(e::cap_slot_named(e::CAP_NOTIFICATION, b"display-notif-send").unwrap_or(FB_NOTIF_SLOT), 1);
        }
        OutEvent::ProtocolError => e::log(ERR),
    };
    // Unified serve loop: multiplex the client connection (Wayland wire frames) and
    // device input (shared event ring) in one non-blocking loop. The client may
    // disconnect (Closed) at any time; we keep running as a persistent desktop
    // service, draining input events as they arrive. No phase blocks forever on a
    // dead client endpoint.
    let evslot = e::cap_slot_named(e::CAP_SHAREDPAGE, b"input-ring-rw");
    let ev = match evslot.and_then(|s| e::map_shared(s)) { Some(p) => p, None => e::exit(0) };
    // Multi-device input ring: up to MAX_INPUT_DEV slots of 64 bytes each. Each
    // device driver (keyboard, tablet, …) owns one slot (single writer); we scan
    // them all and react to whichever advanced its seq.
    const MAX_INPUT_DEV: usize = 8;
    let mut last_seq = [0u64; MAX_INPUT_DEV];
    for i in 0..MAX_INPUT_DEV {
        last_seq[i] = e::volatile_read_u64(ev, i * 64);
    }
    let in_notif = e::cap_slot_named(e::CAP_NOTIFICATION, b"input-notif-recv").unwrap_or(INPUT_NOTIF_SLOT);
    let mut client_open = true;
    loop {
        let mut did_work = false;

        // (1) Service the client, if still connected: non-blocking receive of up to
        // 8 words of the wire stream, then decode any complete frames.
        if client_open {
            let mut words = [0u64; 8];
            let n = e::recvv_nb(e::find_endpoint().unwrap_or(u64::MAX), &mut words);
            if n == 0 {
                // No client message pending this instant. If the client has gone
                // away we will simply never see more; keep serving input below.
            } else {
                did_work = true;
                for w in &words[..n] {
                    for b in w.to_ne_bytes() {
                        if acc_len < acc.len() {
                            acc[acc_len] = b;
                            acc_len += 1;
                        }
                    }
                }
                let _ = wayland::transport::process_bytes(&mut acc, &mut acc_len, &mut sess, &mut on_event);
            }
        }

        // (2) Drain any device input events published to the shared ring. Each
        // device driver owns a 64-byte slot; react to any slot whose seq advanced.
        let mut ev_ready: Option<(u64, u64, u32)> = None;
        for i in 0..MAX_INPUT_DEV {
            let seq = e::volatile_read_u64(ev, i * 64);
            if seq != last_seq[i] {
                last_seq[i] = seq;
                let etype = e::volatile_read_u32(ev, i * 64 + 8);
                let ecode = e::volatile_read_u32(ev, i * 64 + 16);
                // SAFETY: volatile MMIO access to a kernel-mapped device register window.
                let eval = e::volatile_read_u32(ev, i * 64 + 24);
                if etype != 0 {
                    ev_ready = Some((etype as u64, ecode as u64, eval));
                    break;
                }
            }
        }
        if let Some((etype, ecode, eval)) = ev_ready {
            did_work = true;
            // Linux input: EV_KEY=1 (btn high=press), EV_REL=2, EV_ABS=3 (x=0,y=1)
            match etype {
                1 => {
                    if ecode == 0x110 && eval == 1 {
                        let (px, py) = sess.pointer_pos();
                        let hit = sess.pointer_click(px, py);
                        e::log(0xA100 | (hit.unwrap_or(0) as u64 & 0xffff));
                    } else {
                        sess.keyboard_key(ecode as u32, eval != 0);
                    }
                }
                2 | 3 => {
                    let (cx, cy) = sess.pointer_pos();
                    let (nx, ny) = if ecode == 0 { (eval as i32, cy >> 8) } else { (cx >> 8, eval as i32) };
                    sess.pointer_motion(nx << 8, ny << 8);
                    e::log(0xA101 | ((nx as u64 & 0xffff) << 16));
                }
                _ => {}
            }
            // Re-render and present the new frame to the GPU.
            let _h = sess.render_frame();
            e::notify_bits(e::cap_slot_named(e::CAP_NOTIFICATION, b"display-notif-send").unwrap_or(FB_NOTIF_SLOT), 1);
        }

        // (3) Nothing to do: block on the input notification (wakes on a real event),
        // with a short sleep as a safety net so client-only traffic also progresses.
        if !did_work {
            if client_open {
                // Yield briefly so a pending client send can rendezvous, then retry.
                e::sleep(1);
            } else {
                // No client; wait for the next input event interrupt/notification.
                let _ = e::wait_notify(in_notif);
            }
        }
    }
}
