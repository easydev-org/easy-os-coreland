//! persistprobe — QEMU regression for overlay persistence (P1 §10.2).
//!
//! Manifest: `minixfsd` (writable lower) -> `vfsd` (overlay) -> `persistprobe`.
//! The probe writes `/note.txt` in the overlay, calls OP_SYNC_OVERLAY to
//! persist the overlay to the minixfsd lower (`/upper.img`), then re-opens a
//! fresh overlay session and calls OP_RESTORE_OVERLAY, checking `/note.txt`
//! comes back. Prints PERSISTPROBE_OK.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{fs, startup};

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[persistprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nPERSISTPROBE_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_FS_OPEN (vfsd).
        let fs_ep = startup::cap_slot(2).unwrap_or(0);
        if fs_ep == 0 { fail(b"missing IF_FS_OPEN cap"); }
        let mut c = match fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(vfsd)"),
        };
        let want: &[u8] = b"overlay persisted\n";
        // P2.4 note: minixfsd currently serves its 2 MiB image from an
        // alloc_frame Frame (qemu_persist.ncl cap[2] = alloc_frame), so the
        // overlay sync is proven across sessions within one boot; surviving a
        // reboot needs minixfsd's block device to be the virtio-blkd disk
        // (documented in docs/p0-p2-status.md). Keep the single-boot
        // sync/restore round-trip here.
        if c.write_at(b"/note.txt", 0, want).is_err() { fail(b"write /note.txt"); }
        // Persist the overlay to the minixfsd lower.
        match c.sync_overlay(b"/upper.img") {
            Ok(n) if n > 14 => {}
            Ok(_) => fail(b"sync_overlay short"),
            Err(er) => {
                e::console_write(b"[persistprobe] sync err=");
                let mut b = [0u8; 12]; let mut m = 0usize;
                let mut v = er as u64;
                if v == 0 { b[0] = b'0'; m = 1; }
                while v > 0 { b[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
                while m > 0 { m -= 1; e::console_put(b[m]); }
                e::console_write(b"\n");
                fail(b"sync_overlay")
            }
        }
        // Fresh session: restore from the persisted overlay.
        let mut c2 = match fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open #2"),
        };
        match c2.restore_overlay(b"/upper.img") {
            Ok(n) if n >= 1 => {}
            Ok(_) => fail(b"restore_overlay empty"),
            Err(_) => fail(b"restore_overlay"),
        }
        let mut buf = [0u8; 64];
        let n = match c2.read(b"/note.txt", &mut buf) {
            Ok(n) => n,
            Err(_) => fail(b"read /note.txt after restore"),
        };
        if n != want.len() || &buf[..n] != want { fail(b"restored content mismatch"); }
        e::console_write(b"[persistprobe] overlay sync + restore ok\n");
        e::console_write(b"PERSISTPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[persistprobe] panic\nPERSISTPROBE_FAIL\n");
    e::exit(127)
}
