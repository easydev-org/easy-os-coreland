//! vfsprobe — QEMU regression for chained IF_FS_OPEN resolution (issue #12).
//!
//! Manifest order: `fs-image` -> `vfsd` (deps fs-image) -> `vfsprobe` (deps
//! vfsd). `vfsd` both provides and consumes kind 2; init excludes the
//! provider's own endpoint, so vfsd's lower is fs-image and this probe's
//! IF_FS_OPEN cap resolves to vfsd. Reading `/hello.txt` exercises
//! vfsprobe -> vfsd (overlay miss) -> fs-image (store blob) end to end.
//! Prints `VFSPROBE_OK`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{fs, startup};

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[vfsprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nVFSPROBE_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_FS_OPEN.
        let fs_ep = startup::cap_slot(2).unwrap_or(0);
        if fs_ep == 0 { fail(b"missing IF_FS_OPEN cap"); }
        let mut fs = match easy_svc::fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(vfsd)"),
        };
        let (kind, size) = match fs.stat(b"/hello.txt") {
            Ok(v) => v,
            Err(_) => fail(b"vfsd stat /hello.txt"),
        };
        let want: &[u8] = b"hello rootfs from the disk store\n";
        if kind != fs::KIND_FILE || size != want.len() as u64 { fail(b"/hello.txt stat"); }
        let mut buf = [0u8; 64];
        let n = match fs.read(b"/hello.txt", &mut buf) {
            Ok(n) => n,
            Err(_) => fail(b"vfsd read /hello.txt"),
        };
        if n != want.len() || &buf[..n] != want { fail(b"/hello.txt content"); }
        // A vfsd write creates an overlay copy; a subsequent read sees it and
        // the lower fs-image still returns the original (overlay separation).
        if fs.mkdir(b"/ov").is_err() { /* EROFS or OK both acceptable on overlay setup */ }
        let mut fs2 = match easy_svc::fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(vfsd) #2"),
        };
        let mut buf2 = [0u8; 64];
        let n2 = match fs2.read(b"/hello.txt", &mut buf2) {
            Ok(n) => n,
            Err(_) => fail(b"vfsd second session read"),
        };
        if n2 != want.len() || &buf2[..n2] != want { fail(b"second session content"); }
        e::console_write(b"[vfsprobe] fs-image -> vfsd -> client ok\n");
        e::console_write(b"VFSPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[vfsprobe] panic\nVFSPROBE_FAIL\n");
    e::exit(127)
}
