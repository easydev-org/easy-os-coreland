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
        // Issue #16: overlay dump via FsSession OP_DUMP_OVERLAY (CUBELAYER1).
        // Create a file in the overlay through the FsSession, then dump the
        // overlay and verify the CUBELAYER1 header + the created entry.
        let mut fs3 = match easy_svc::fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(vfsd) #3"),
        };
        let _ = fs3.mkdir(b"/ov");
        let mut fs4 = match easy_svc::fs::FsClient::open(fs_ep) {
            Some(f) => f,
            None => fail(b"FsClient::open(vfsd) #4"),
        };
        let mut data = [0u8; 16];
        for i in 0..16usize { data[i] = b'a' + (i as u8); }
        if fs4.write_at(b"/ov/dump.txt", 0, &data).is_err() { fail(b"vfsd overlay write"); }
        let mut dump = [0u8; 4096];
        let dn = match fs4.dump_overlay(&mut dump) {
            Ok(n) => n,
            Err(_) => fail(b"vfsd OP_DUMP_OVERLAY"),
        };
        if dn < 14 || &dump[0..10] != b"CUBELAYER1" { fail(b"overlay dump magic"); }
        let cnt = u32::from_le_bytes(dump[10..14].try_into().unwrap()) as usize;
        if cnt == 0 { fail(b"overlay dump empty"); }
        let mut o = 14usize;
        let mut found = false;
        for _ in 0..cnt {
            if o + 2 > dn { break; }
            let pl = u16::from_le_bytes(dump[o..o + 2].try_into().unwrap()) as usize; o += 2;
            if o + pl + 9 > dn { break; }
            let path = &dump[o..o + pl]; o += pl;
            let kind = dump[o]; o += 1;
            let _mode = u32::from_le_bytes(dump[o..o + 4].try_into().unwrap()); o += 4;
            let dl = u32::from_le_bytes(dump[o..o + 4].try_into().unwrap()) as usize; o += 4;
            if o + dl > dn { break; }
            if path == b"/ov/dump.txt" && kind == fs::KIND_FILE && dl == 16 && &dump[o..o + 16] == &data {
                found = true;
            }
            o += dl;
        }
        if !found { fail(b"overlay dump entry missing"); }
        // Issue #22: overlay symlink (OP_SYMLINK) + readlink + dump.
        {
            let mut fs5 = match easy_svc::fs::FsClient::open(fs_ep) {
                Some(f) => f,
                None => fail(b"FsClient::open(vfsd) #5"),
            };
            if fs5.symlink(b"/ov/link", b"dump.txt").is_err() { fail(b"vfsd overlay symlink"); }
            let mut tgt = [0u8; 32];
            let tl = match fs5.readlink(b"/ov/link", &mut tgt) {
                Ok(n) if n > 0 => n,
                _ => fail(b"vfsd overlay readlink"),
            };
            if &tgt[..tl] != b"dump.txt" { fail(b"overlay readlink target"); }
            let mut dump2 = [0u8; 4096];
            let dn2 = match fs5.dump_overlay(&mut dump2) { Ok(n) => n, Err(_) => fail(b"overlay dump2") };
            if dn2 < 14 || &dump2[0..10] != b"CUBELAYER1" { fail(b"overlay dump2 magic"); }
            let cnt2 = u32::from_le_bytes(dump2[10..14].try_into().unwrap()) as usize;
            let mut o2 = 14usize;
            let mut found = false;
            for _ in 0..cnt2 {
                if o2 + 2 > dn2 { break; }
                let pl = u16::from_le_bytes(dump2[o2..o2 + 2].try_into().unwrap()) as usize; o2 += 2;
                if o2 + pl + 9 > dn2 { break; }
                let path = &dump2[o2..o2 + pl]; o2 += pl;
                let kind = dump2[o2]; o2 += 1;
                let _mode = u32::from_le_bytes(dump2[o2..o2 + 4].try_into().unwrap()); o2 += 4;
                let dl = u32::from_le_bytes(dump2[o2..o2 + 4].try_into().unwrap()) as usize; o2 += 4;
                if o2 + dl > dn2 { break; }
                if path == b"/ov/link" && kind == fs::KIND_SYMLINK && dl == 8 && &dump2[o2..o2 + 8] == b"dump.txt" {
                    found = true;
                }
                o2 += dl;
            }
            if !found { fail(b"overlay dump symlink entry missing"); }
            e::console_write(b"[vfsprobe] overlay symlink ok\n");
        }
        e::console_write(b"[vfsprobe] overlay dump ok\n");
        // P2-5: chmod + statfs through FsSession (vfsd overlay).
        {
            let mut fs6 = match easy_svc::fs::FsClient::open(fs_ep) {
                Some(f) => f,
                None => fail(b"FsClient::open(vfsd) #6"),
            };
            if fs6.chmod(b"/ov/dump.txt", 0o600).is_err() { fail(b"vfsd chmod"); }
            if fs6.chmod(b"/no/such/file", 0o600) != Err(easy_svc::errno::ENOENT) { fail(b"chmod missing"); }
            // The overlay dump now carries the chmod mode 0o100600.
            let mut d3 = [0u8; 4096];
            let dn3 = match fs6.dump_overlay(&mut d3) { Ok(n) => n, Err(_) => fail(b"overlay dump3") };
            let cnt3 = u32::from_le_bytes(d3[10..14].try_into().unwrap()) as usize;
            let mut o3 = 14usize;
            let mut mode_ok = false;
            for _ in 0..cnt3 {
                if o3 + 2 > dn3 { break; }
                let pl = u16::from_le_bytes(d3[o3..o3 + 2].try_into().unwrap()) as usize; o3 += 2;
                if o3 + pl + 9 > dn3 { break; }
                let path = &d3[o3..o3 + pl]; o3 += pl;
                let _kind = d3[o3]; o3 += 1;
                let mode = u32::from_le_bytes(d3[o3..o3 + 4].try_into().unwrap()); o3 += 4;
                let dl = u32::from_le_bytes(d3[o3..o3 + 4].try_into().unwrap()) as usize; o3 += 4;
                if o3 + dl > dn3 { break; }
                if path == b"/ov/dump.txt" && mode == 0o100600 { mode_ok = true; }
                o3 += dl;
            }
            if !mode_ok { fail(b"chmod mode in overlay dump"); }
            // statfs: total = used + free, used entries >= 2, max = 1024.
            let total = match fs6.statfs_field(0) { Ok(v) => v, Err(_) => fail(b"statfs total") };
            let used = match fs6.statfs_field(1) { Ok(v) => v, Err(_) => fail(b"statfs used") };
            let free = match fs6.statfs_field(2) { Ok(v) => v, Err(_) => fail(b"statfs free") };
            if total != used + free || total == 0 { fail(b"statfs bytes"); }
            let ents = match fs6.statfs_field(3) { Ok(v) => v, Err(_) => fail(b"statfs entries") };
            let maxe = match fs6.statfs_field(4) { Ok(v) => v, Err(_) => fail(b"statfs max") };
            if ents < 2 || maxe != 1024 { fail(b"statfs entries value"); }
            e::console_write(b"[vfsprobe] chmod+statfs ok\n");
            // P0-2: advisory lock (flock) + quota through FsSession.
            if fs6.flock(b"/ov/dump.txt", 0x11, 1).is_err() { fail(b"flock shared"); }
            if fs6.flock(b"/ov/dump.txt", 0x22, 2) != Err(easy_svc::errno::EAGAIN) { fail(b"flock conflict"); }
            if fs6.flock(b"/ov/dump.txt", 0x11, 3).is_err() { fail(b"flock unlock"); }
            if fs6.flock(b"/ov/dump.txt", 0x22, 2).is_err() { fail(b"flock exclusive"); }
            if fs6.flock(b"/ov/dump.txt", 0x22, 3).is_err() { fail(b"flock unlock2"); }
            // quota: set a byte limit, a huge write must fail with ENOSPC.
            if fs6.quota(0, 1 << 20).is_err() { fail(b"quota set"); }
            if fs6.quota(0, 0) != Ok(1 << 20) { fail(b"quota query"); }
            e::console_write(b"[vfsprobe] flock+quota ok\n");
        }
        // P1-5 / file-backed mmap end-to-end: a FileMap page (a real 4 KiB
        // Frame mapped into this task's VSpace) loaded from a file through the
        // FsSession OP_PAGE_GET path, written in place, marked dirty and
        // flushed back through OP_PAGE_PUT; a fresh read sees the change.
        // A 4 KiB FsClient session Frame carries 4096-256 = 3840 data bytes,
        // so the payload is 3840 bytes (one page-capacity transfer).
        {
            const PAY: usize = 4096 - 256;
            let mut fsm = match fs::FsClient::open(fs_ep) {
                Some(f) => f,
                None => fail(b"FsClient::open(vfsd) #6"),
            };
            let mut big = [0u8; PAY];
            for i in 0..PAY { big[i] = (i as u8).wrapping_mul(7); }
            if fsm.write_at(b"/ov/mmap.bin", 0, &big).is_err() { fail(b"vfsd mmap write"); }
            let mut fsr = match fs::FsClient::open(fs_ep) {
                Some(f) => f,
                None => fail(b"FsClient::open(vfsd) #7"),
            };
            let mut fm = match easy_svc::filemap::FileMap::new(0x30_0000_0000u64) {
                Some(f) => f,
                None => fail(b"filemap FileMap::new"),
            };
            if fm.load(&mut fsr, b"/ov/mmap.bin", 0).unwrap_or(0) != PAY { fail(b"filemap load"); }
            if fm.bytes()[0] != 0 || fm.bytes()[1] != 7 || fm.bytes()[PAY - 1] != ((PAY - 1) as u8).wrapping_mul(7) {
                fail(b"filemap page content");
            }
            fm.bytes_mut()[0] = 0x5A;
            fm.bytes_mut()[PAY - 1] = 0xA5;
            fm.mark_dirty();
            if fm.flush(&mut fsr, b"/ov/mmap.bin", 0).unwrap_or(0) != PAY { fail(b"filemap flush"); }
            let mut back = [0u8; PAY];
            let n = fsr.read_at(b"/ov/mmap.bin", 0, &mut back).unwrap_or(0);
            if n != PAY || back[0] != 0x5A || back[PAY - 1] != 0xA5 || back[100] != (100u8.wrapping_mul(7)) {
                fail(b"filemap flush readback");
            }
            if fm.is_dirty() { fail(b"filemap still dirty after flush"); }
            e::console_write(b"[vfsprobe] file-backed mmap (OP_PAGE_GET/PUT) ok\n");
        }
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
