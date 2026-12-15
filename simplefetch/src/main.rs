// simplefetch — download a file over TCP (via the netstack TCP-terminal service)
// and persist it onto the writable minixfs disk (via the fs dataspace WRITE_FROM
// path). End-to-end: net + fs in one userspace program.
//
// Capabilities granted by init (role::FETCH):
//   * netstack request/reply endpoints   -> TCP terminal (OPEN/READ/CLOSE)
//   * fs control page (SharedPage) + fs request/reply endpoints (50/51) -> files
//
// Target: read from the disk file "/fetch.cfg" (written by the test harness),
// format "IP:PORT". simplefetch opens a TCP connection there, sends a minimal
// HTTP/1.0 GET (Host derived from the config or a default), strips the response
// headers, and writes the body to "/download.html" on the same minixfs disk.
// This exercises a REAL public fetch (e.g. example.org) end to end.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use libeasyrt as e;

// Destination on the minixfs disk (HTTP response body).
const DEST: &[u8] = b"/download.html";
// Where the target IP:PORT + Host header are read from.
const CFG: &[u8] = b"/fetch.cfg";
const MAX: usize = 1 << 20; // 1 MiB

// .bss scratch (kept off the small user stack).
static mut DLBUF: [u8; MAX] = [0u8; MAX];
static mut DLEN: usize = 0;

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! { main_() }

fn main_() -> ! {
    e::log(0x7101); // simplefetch up

    // ---- resolve capabilities (order = init role::FETCH grant order) ----
    // init grants, in order: net req(SEND), net rep(RECV), fs control page,
    // fs req(SEND, ep50), fs rep(RECV, ep51). find_endpoint_nth returns ENDPOINT
    // caps by their table order, so:
    //   nth(0)=net req, nth(1)=net rep, nth(2)=fs req, nth(3)=fs rep.
    // net endpoint ordinals DERIVED from preset::FETCH — never hand-coded.
    let net_req = match e::find_endpoint_nth(manifest::ep_nth(manifest::preset::FETCH, manifest::iface::TCP_REQ_SEND)) { Some(x)=>x, None=>{e::log(0x7102);e::exit(1)} };
    let net_rep = match e::find_endpoint_nth(manifest::ep_nth(manifest::preset::FETCH, manifest::iface::TCP_REP_RECV)) { Some(x)=>x, None=>{e::log(0x7103);e::exit(1)} };

    // fs control page: init grants it as our SharedPage#0.
    let fs_page_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s)=>s, None=>{e::log(0x7104);e::exit(1)} };
    let mut fs_ctl = match e::SharedPage::map(fs_page_slot, 4096) { Some(p)=>p, None=>{e::log(0x7105);e::exit(1)} };
    // fs endpoints are ENDPOINT caps #2 and #3 (granted after net). Use positional
    // discovery, not cap_find(50): the objid is opaque and cap_find matches internal
    // object ids, not the endpoint the minixfs listens on.
    let fs_req = e::find_endpoint_nth(manifest::ep_nth(manifest::preset::FETCH, manifest::iface::FS_REQ_SEND));
    let fs_rep = e::find_endpoint_nth(manifest::ep_nth(manifest::preset::FETCH, manifest::iface::FS_REP_RECV));
    let (fs_req, fs_rep) = match (fs_req, fs_rep) {
        (Some(a), Some(b)) => (a, b),
        _ => { e::log(0x7106); e::exit(1) }
    };
    e::log(0x7107 | ((((fs_req&0xff) as u64))<<16) | ((((fs_rep&0xff) as u64))<<24));
    e::log(0x7108 | ((((net_req&0xff) as u64))<<16) | ((((net_rep&0xff) as u64))<<24));

    // ---- connect ----
    // ---- read target config "/fetch.cfg" (format: "IP:PORT"; optional 2nd line Host) ----
    let mut cfgbuf = [0u8; 256];
    let cfg = match e::fs_read_all(fs_req, fs_rep, &mut fs_ctl, CFG) {
        Some((b, n)) => { let n = core::cmp::min(n, cfgbuf.len()); cfgbuf[..n].copy_from_slice(&b.as_slice()[..n]); n }
        None => { e::log(0x7114); e::exit(1); }
    };
    e::log(0x7115 | (((cfg as u64) & 0xffff) << 16));
    // Split first line (IP:PORT) and optional second line (Host).
    let mut nl = cfg;
    for k in 0..cfg { if cfgbuf[k] == b'\n' { nl = k; break; } }
    let endpoint = &cfgbuf[..nl];
    let host: &[u8] = if nl < cfg {
        let h0 = nl + 1;
        let mut h1 = cfg;
        for k in h0..cfg { if cfgbuf[k] == b'\n' || cfgbuf[k] == b'\r' { h1 = k; break; } }
        &cfgbuf[h0..h1]
    } else { b"example.org" };

    // Build "connect:IP:PORT".
    let mut spec = [0u8; 64];
    let pre = b"connect:";
    spec[..pre.len()].copy_from_slice(pre);
    let mut sl = pre.len();
    for &c in endpoint.iter() { if sl < spec.len() { spec[sl] = c; sl += 1; } }
    if !e::tcp_open(net_req, net_rep, &spec[..sl]) { e::log(0x7110); e::exit(1); }
    let mut t = 0u64;
    while !e::tcp_connected(net_req, net_rep) {
        e::sleep(5); t += 1;
        if t > 600 { e::log(0x7111); e::exit(1); }
    }
    e::log(0x7112); // connected

    // ---- send a minimal HTTP/1.0 GET (Connection: close => server closes at end) ----
    {
        let mut buf = match e::SharedBuffer::create(256) { Some(b)=>b, None=>{e::log(0x7113);e::exit(1)} };
        let mut req = [0u8; 256];
        let parts: [&[u8]; 5] = [b"GET / HTTP/1.0\r\nHost: ", host, b"\r\nConnection: close\r\n\r\n", b"", b""];
        let mut rl = 0usize;
        for p in parts.iter() { for &c in p.iter() { if rl < req.len() { req[rl] = c; rl += 1; } } }
        { let d = buf.as_mut_slice(); d[..rl].copy_from_slice(&req[..rl]); }
        let _ = e::tcp_write(net_req, net_rep, &buf, rl);
        e::log(0x7116 | (((rl as u64) & 0xffff) << 16));
    }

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

    // ---- strip HTTP response headers: body starts after the first CRLFCRLF ----
    let body_off = {
        let d = unsafe { e::slice_at(core::ptr::addr_of!(DLBUF) as usize, total) };
        let mut off = 0usize;
        let mut k = 0usize;
        while k + 3 < total {
            if d[k] == b'\r' && d[k+1] == b'\n' && d[k+2] == b'\r' && d[k+3] == b'\n' { off = k + 4; break; }
            k += 1;
        }
        off
    };
    let body_len = if body_off <= total { total - body_off } else { 0 };
    e::log(0x7117 | (((body_off as u64) & 0xffff) << 16));
    e::log(0x7119 | (((body_len as u64) & 0xffff) << 16));
    if body_len == 0 { e::log(0x7118); e::exit(1); }

    // ---- persist the BODY to disk in ONE dataspace transfer ----
    // SAFETY: DLBUF/DLEN set above; immutable borrow for the write.
    let data = unsafe { e::slice_at(core::ptr::addr_of!(DLBUF) as usize + body_off, body_len) };
    if e::fs_write_all(fs_req, fs_rep, &mut fs_ctl, DEST, data) {
        e::log(0x7130); // saved
    } else {
        e::log(0x7131); e::exit(1);
    }
    e::log(0x71FF); // done
    e::exit(0)
}
