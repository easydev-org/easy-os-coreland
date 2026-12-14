// simplefetch — download a file over TCP (via the netstack TCP-terminal service)
// and persist it onto the writable minixfs disk (via the fs dataspace WRITE_FROM
// path). End-to-end: net + fs in one userspace program.
//
// Capabilities granted by init (role::FETCH):
//   * netstack request/reply endpoints   -> TCP terminal (OPEN/READ/CLOSE)
//   * fs control page (SharedPage) + fs request/reply endpoints (50/51) -> files
//
// Command source: this build hardcodes the target as "connect:10.0.2.2:9999" and
// destination "/download.bin" (a manifest/CLI front-end can be layered later).
// It reads into a fixed .bss buffer, then writes the whole thing in one dataspace
// transfer (no per-chunk IPC), which minixfs commits with WRITE_FROM.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use libeasyrt as e;

// Destination on the minixfs disk.
const DEST: &[u8] = b"/download.bin";
// Remote endpoint (slirp: 10.0.2.2 == host loopback).
const SPEC: &[u8] = b"connect:10.0.2.2:9999";
// Max download size we buffer locally.
const MAX: usize = 1 << 20; // 1 MiB

// .bss scratch (kept off the small user stack).
static mut DLBUF: [u8; MAX] = [0u8; MAX];
static mut DLEN: usize = 0;

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! { main_() }

fn main_() -> ! {
    e::log(0x7101); // simplefetch up

    // ---- resolve endpoints ----
    // NETCLIENT endpoints are granted first (SEND req / RECV rep) -> nth(0), nth(1).
    // FS endpoints follow. But find_endpoint_nth returns by global ENDPOINT order,
    // so we resolve both roles up front. We expect 4 endpoint caps:
    //   0: net req, 1: net rep, 2: fs req(50), 3: fs rep(51)
    // The fs request/reply ids (50/51) are stable; use cap_find when possible.
    let net_req = match e::find_endpoint_nth(0) { Some(x)=>x, None=>{e::log(0x7102);e::exit(1)} };
    let net_rep = match e::find_endpoint_nth(1) { Some(x)=>x, None=>{e::log(0x7103);e::exit(1)} };

    // fs control page: init grants it as a SharedPage (we map SharedPage#0).
    let fs_page_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s)=>s, None=>{e::log(0x7104);e::exit(1)} };
    let mut fs_ctl = match e::SharedPage::map(fs_page_slot, 4096) { Some(p)=>p, None=>{e::log(0x7105);e::exit(1)} };
    // fs endpoints commonly granted at nth(2), nth(3) — but if the numbers line up
    // with cap_find(50/51) prefer that (stable ids shared with minixfs).
    // fs endpoints are granted AFTER the two net endpoints (init FETCH order),
    // so they are ENDPOINT caps #2 and #3 in our table. Use positional discovery
    // (the objid is opaque; cap_find(50) would match by internal object id, not
    // the endpoint the minixfs listens on).
    let fs_req = e::find_endpoint_nth(2);
    let fs_rep = e::find_endpoint_nth(3);
    let (fs_req, fs_rep) = match (fs_req, fs_rep) {
        (Some(a), Some(b)) => (a, b),
        _ => { e::log(0x7106); e::exit(1) }
    };
    e::log(0x7107 | ((((fs_req&0xff) as u64))<<16) | ((((fs_rep&0xff) as u64))<<24));
    e::log(0x7108 | ((((net_req&0xff) as u64))<<16) | ((((net_rep&0xff) as u64))<<24));

    // ---- connect ----
    if !e::tcp_open(net_req, net_rep, SPEC) { e::log(0x7110); e::exit(1); }
    let mut t = 0u64;
    while !e::tcp_connected(net_req, net_rep) {
        e::sleep(5); t += 1;
        if t > 600 { e::log(0x7111); e::exit(1); }
    }
    e::log(0x7112); // connected

    // ---- download into DLBUF ----
    let buf = match e::SharedBuffer::create(MAX) { Some(b)=>b, None=>{e::log(0x7113);e::exit(1)} };
    let mut total = 0usize;
    let mut idle = 0u64;
    loop {
        if total >= MAX { break; }
        let want = MAX - total;
        let r = e::tcp_read(net_req, net_rep, &buf, want) as usize;
        if r == 0 {
            idle += 1;
            if idle > 100 && !e::tcp_connected(net_req, net_rep) { break; }
            if idle > 3000 { break; }
            e::sleep(1);
            continue;
        }
        idle = 0;
        e::log(0x7123 | ((((r as u64)&0xffff)<<16)) | ((((total as u64)&0xffff))<<32));
        // Copy freshly-read bytes from the shared buffer into our .bss stash.
        // SAFETY: single-threaded; DLBUF is private .bss and bytes 0..MAX are valid.
        let dst = unsafe { e::slice_at_mut(core::ptr::addr_of_mut!(DLBUF) as usize, MAX) };
        dst[total..total + r].copy_from_slice(&buf.as_slice()[..r]);
        total += r;
    }
    // SAFETY: single-task static.
    unsafe { DLEN = total; }
    e::log(0x7120 | (((total as u64) & 0xffff) << 16));
    e::tcp_close(net_req, net_rep);
    if total == 0 { e::log(0x7121); e::exit(1); }

    // ---- persist to the disk in ONE dataspace transfer ----
    // SAFETY: DLBUF/DLEN set above; immutable borrow for the write.
    let data = unsafe { e::slice_at(core::ptr::addr_of!(DLBUF) as usize, total) };
    if e::fs_write_all(fs_req, fs_rep, &mut fs_ctl, DEST, data) {
        e::log(0x7130); // saved
    } else {
        e::log(0x7131); e::exit(1);
    }
    e::log(0x71FF); // done
    e::exit(0)
}
