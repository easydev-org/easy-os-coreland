//! minixprobe — fs-minix writable filesystem persistence probe (P3.11).
//!
//! Opens the fs-minix FsSession service on the IF_FS_OPEN cap, writes a file
//! (`/persist.txt`), recreates a second session and reads it back, then
//! checks the data survived through the server's block layer. Prints
//! `MINIXPROBE_OK`.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{fs, startup};

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[minixprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nMINIXPROBE_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] alloc_frame (2 MiB
        // block image), [3] IF_FS_OPEN (fs-minix).
        let fs_ep = startup::cap_slot(3).unwrap_or(0);
        if fs_ep == 0 { fail(b"missing IF_FS_OPEN cap"); }
        let mut c = match fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(fs-minix)"),
        };
        // P1-4 reboot persistence: on a second boot (same disk image) the
        // previous boot's /keep.txt is still on the virtio-blk disk. Detect
        // that and report the reboot path instead of rewriting.
        {
            let keep: &[u8] = b"kept across reboot\n";
            let mut kb = [0u8; 64];
            if let Ok(n) = c.read(b"/keep.txt", &mut kb) {
                if n == keep.len() && &kb[..n] == keep {
                    e::console_write(b"[minixprobe] reboot: /keep.txt survived on disk\n");
                    e::console_write(b"MINIXPROBE_REBOOT_OK\n");
                    e::console_write(b"MINIXPROBE_OK\n");
                    loop { e::yield_now(); }
                }
            }
        }
        let keep: &[u8] = b"kept across reboot\n";
        if c.write_at(b"/keep.txt", 0, keep).is_err() { fail(b"write /keep.txt"); }
        let want: &[u8] = b"minix persistence test\n";
        match c.write_at(b"/persist.txt", 0, want) {
            Ok(n) if n == want.len() => {}
            Ok(n) => {
                let mut b = [0u8; 32];
                let mut l = 0usize;
                for &x in b"write short " { b[l] = x; l += 1; }
                let mut v = n as u64;
                let mut d = [0u8; 12]; let mut m = 0usize;
                if v == 0 { d[0] = b'0'; m = 1; }
                while v > 0 { d[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
                while m > 0 { m -= 1; b[l] = d[m]; l += 1; }
                b[l] = b'\n'; l += 1;
                e::console_write(&b[..l]);
                fail(b"write /persist.txt")
            }
            Err(code) => {
                let mut b = [0u8; 32];
                let mut l = 0usize;
                for &x in b"write err " { b[l] = x; l += 1; }
                let mut v = code as u64;
                let mut d = [0u8; 12]; let mut m = 0usize;
                if v == 0 { d[0] = b'0'; m = 1; }
                while v > 0 { d[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
                while m > 0 { m -= 1; b[l] = d[m]; l += 1; }
                b[l] = b'\n'; l += 1;
                e::console_write(&b[..l]);
                fail(b"write /persist.txt");
            }
        }
        // Second session: re-open and read back.
        let mut c2 = match fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open#2"),
        };
        let mut buf = [0u8; 64];
        let n = match c2.read(b"/persist.txt", &mut buf) {
            Ok(n) => n,
            Err(_) => fail(b"read /persist.txt"),
        };
        if n != want.len() || &buf[..n] != want { fail(b"persist content"); }
        // P3.13: chmod round-trip (permission bits in the inode).
        if let Err(code) = c2.chmod(b"/persist.txt", 0o600) {
            let mut b = [0u8; 32]; let mut l = 0usize;
            for &x in b"chmod err " { b[l] = x; l += 1; }
            let mut v = code as u64; let mut d = [0u8; 12]; let mut m = 0usize;
            if v == 0 { d[0] = b'0'; m = 1; }
            while v > 0 { d[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
            while m > 0 { m -= 1; b[l] = d[m]; l += 1; }
            b[l] = b'\n'; l += 1; e::console_write(&b[..l]);
            fail(b"chmod /persist.txt");
        }
        // Directory create + stat.
        if c2.mkdir(b"/probe").is_err() { fail(b"mkdir /probe"); }
        match c2.stat(b"/probe") {
            Ok((k, _)) if k == fs::KIND_DIR => {}
            _ => fail(b"stat /probe"),
        }
        // Unlink then confirm gone.
        if c2.unlink(b"/persist.txt").is_err() { fail(b"unlink /persist.txt"); }
        if c2.stat(b"/persist.txt").is_ok() { fail(b"unlinked file still visible"); }
        e::console_write(b"[minixprobe] write/read/mkdir/unlink ok\n");
        e::console_write(b"MINIXPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[minixprobe] panic\nMINIXPROBE_FAIL\n");
    e::exit(127)
}
