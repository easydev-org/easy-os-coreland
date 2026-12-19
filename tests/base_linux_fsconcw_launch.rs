//! base_linux_fsconcw_launch.rs — run the REAL minixfs server backed by a host file,
//! with TWO concurrent write clients. Like base_linux_fs_launch but spawns clientA
//! and clientB back-to-back (both released before either is waited on) so their
//! writes/reads race on the shared fs server. base-linux counterpart of
//! fs_concw_regress.
#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

include!("bl_fs_hostblk_img.rs"); // const HOSTBLK: &[u8]
include!("bl_fs_minixfs_img.rs"); // const MINIXFS: &[u8]
include!("bl_fs_clienta_img.rs"); // const CLIENTA: &[u8]
include!("bl_fs_clientb_img.rs"); // const CLIENTB: &[u8]

const PASS: u64 = 0xA0_000C;
const FAIL: u64 = 0xA0_00FD;

fn main() -> ! {
    e::console_write(b"[baselinux] minixfs + TWO concurrent write clients\n");

    let dpage = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(FAIL | (1 << 16)); e::exit(1) }
    };
    let blk_req = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };
    let blk_rep = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };
    let fs_open = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };

    let bpid = match linux::spawn_suspended(HOSTBLK) { Some(p) => p, None => { e::log(FAIL | (3 << 16)); e::exit(1) } };
    let _ = e::cap_copy_named(dpage, bpid as usize, 0, b"blk-data");
    let _ = e::cap_copy_named(blk_req, bpid as usize, 0, b"blk-req");
    let _ = e::cap_copy_named(blk_rep, bpid as usize, 0, b"blk-rep");
    let _ = linux::release_child(bpid);

    let fpid = match linux::spawn_suspended(MINIXFS) { Some(p) => p, None => { e::log(FAIL | (4 << 16)); e::exit(1) } };
    let _ = e::cap_copy_named(dpage, fpid as usize, 0, b"blk-data");
    let _ = e::cap_copy_named(fs_open, fpid as usize, e::CAP_RECV | e::CAP_GRANT, b"fs-open");
    let _ = e::cap_copy_named(blk_req, fpid as usize, 0, b"blk-req");
    let _ = e::cap_copy_named(blk_rep, fpid as usize, 0, b"blk-rep");
    let _ = linux::release_child(fpid);
    e::sleep(5000);

    // Spawn BOTH clients suspended, grant fs-open, then release both so they race.
    let ca = match linux::spawn_suspended(CLIENTA) { Some(p) => p, None => { e::log(FAIL | (5 << 16)); e::exit(1) } };
    let _ = e::cap_copy_named(fs_open, ca as usize, e::CAP_SEND | e::CAP_GRANT, b"fs-open");
    let cb = match linux::spawn_suspended(CLIENTB) { Some(p) => p, None => { e::log(FAIL | (5 << 16)); e::exit(1) } };
    let _ = e::cap_copy_named(fs_open, cb as usize, e::CAP_SEND | e::CAP_GRANT, b"fs-open");
    let _ = linux::release_child(ca);
    let _ = linux::release_child(cb);

    let ra = linux::wait_child(ca as isize);
    let rb = linux::wait_child(cb as isize);
    e::log(0xA0_000D | ((ra as u64 & 0xf) << 16) | ((rb as u64 & 0xf) << 20));
    if ra == 0 && rb == 0 {
        e::log(PASS);
        e::exit(0);
    } else {
        e::log(FAIL | (6 << 16));
        e::exit(1);
    }
}

e::easy_entry!(main);
