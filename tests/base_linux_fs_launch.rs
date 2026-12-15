//! base_linux_fs_launch.rs — run the REAL minix filesystem server (minixfs_rs,
//! unmodified) NATIVELY on Linux, backed by a HOST FILE via a host-block driver.
//!
//! This writes a minix image on the host, then boots:
//!   launcher (bootinit role) mints blk-data + blk-req/blk-rep + fs-open endpoints,
//!   spawns the REAL hostblk driver (host-file backed) and the REAL minixfs_rs,
//!   wires them EXACTLY as bootinit does, then hands a client the fs-open endpoint.
//! The client does a full FsSession round-trip: read a file, write a file, read it
//! back. Success = BASE_LINUX_FS_PASS (0xA0000A).
//!
//! This proves the actual fs server + a real fs client, no VM, no virtio.

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

include!("bl_fs_hostblk_img.rs"); // const HOSTBLK: &[u8]
include!("bl_fs_minixfs_img.rs"); // const MINIXFS: &[u8]
include!("bl_fs_client_img.rs");  // const CLIENT: &[u8]

const PASS: u64 = 0xA0_000A;
const FAIL: u64 = 0xA0_00FF;

fn main() -> ! {
    e::console_write(b"[baselinux] boot the REAL minixfs over a host-file block driver\n");

    // 1) blk-data: the shared DMA page both hostblk and minixfs map (zero-copy).
    let dpage = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(FAIL | (1 << 16)); e::exit(1) }
    };
    // 2) blk-req/blk-rep and fs-open endpoints.
    let blk_req = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };
    let blk_rep = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };
    let fs_open = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };

    // 3) Spawn hostblk (host-file block driver), grant: blk-data page, blk-req(RECV),
    //    blk-rep(SEND). Name them exactly as the driver looks them up.
    let bpid = match linux::spawn_suspended(HOSTBLK) { Some(p) => p, None => { e::log(FAIL | (3 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(bpid, dpage, e::name_hash(b"blk-data"), 0);
    let _ = linux::grant_hash(bpid, blk_req, e::name_hash(b"blk-req"), 0);
    let _ = linux::grant_hash(bpid, blk_rep, e::name_hash(b"blk-rep"), 0);
    let _ = linux::release_child(bpid);

    // 4) Spawn the REAL minixfs_rs, grant: blk-data page, fs-open(RECV),
    //    blk-req(SEND), blk-rep(RECV). Names match minixfs's lookups.
    let fpid = match linux::spawn_suspended(MINIXFS) { Some(p) => p, None => { e::log(FAIL | (4 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(fpid, dpage, e::name_hash(b"blk-data"), 0);
    let _ = linux::grant_hash(fpid, fs_open, e::name_hash(b"fs-open"), 0);
    let _ = linux::grant_hash(fpid, blk_req, e::name_hash(b"blk-req"), 0);
    let _ = linux::grant_hash(fpid, blk_rep, e::name_hash(b"blk-rep"), 0);
    let _ = linux::release_child(fpid);
    e::sleep(5000); // let blk+fs come up and mount

    // 5) Spawn a REAL fs client, grant it the fs-open endpoint (== INIT_FS_REQ).
    let cpid = match linux::spawn_suspended(CLIENT) { Some(p) => p, None => { e::log(FAIL | (5 << 16)); e::exit(1) } };
    let _ = linux::grant_hash(cpid, fs_open, e::name_hash(b"fs-open"), 0);
    let _ = linux::release_child(cpid);

    let code = linux::wait_child(cpid as isize);
    e::log(0xA0_000B | ((code as u64 & 0xff) << 16));
    if code == 0 {
        e::log(PASS);
        e::exit(0);
    } else {
        e::log(FAIL | (6 << 16));
        e::exit(1);
    }
}

e::easy_entry!(main);
