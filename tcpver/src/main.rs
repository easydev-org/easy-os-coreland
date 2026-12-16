// tcpver — NETCLIENT: exercise the TCP-terminal service end-to-end. Connects
// outbound to a host echo server (10.0.2.2:9999), writes a known 4096-byte
// pattern via a shared dataspace (WRITE), then reads the echoed bytes back into
// the dataspace (READ) and verifies them. Proves open/connect/write/read over
// netstack, in both directions, with only lengths crossing the IPC boundary.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use easyrt as e;

const N: usize = 4096;

fn main() -> ! { server_main() }

easyrt::easy_entry!(main);

fn pat(i: usize) -> u8 { (i * 7 + 11) as u8 }

fn server_main() -> ! {
    e::log(0x7101);
    // Derived from preset::NETCLIENT: client side is TCP_REQ_SEND / TCP_REP_RECV.
    let req = match e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REQ_SEND).as_bytes()) { Some(x)=>x, None=>{ e::log(0x7102); e::exit(1) } };
    let rep = match e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REP_RECV).as_bytes()) { Some(x)=>x, None=>{ e::log(0x7103); e::exit(1) } };

    let ok = e::tcp_open(req, rep, b"connect:10.0.2.2:9999");
    e::log(0x7104 | ((if ok {1u64} else {0}) << 16));
    if !ok { e::exit(1); }

    let mut tries = 0u64;
    while !e::tcp_connected(req, rep) {
        e::sleep(5); tries += 1;
        if tries > 400 { e::log(0x7105); e::exit(1); }
    }
    e::log(0x7106);

    let mut buf = match e::SharedBuffer::create(N) { Some(b)=>b, None=>{ e::log(0x7107); e::exit(1) } };
    for i in 0..N { buf.as_mut_slice()[i] = pat(i); }

    // --- WRITE: stream the whole pattern out. ---
    let mut sent = 0u64;
    let mut guard = 0u64;
    while sent < N as u64 {
        let w = e::tcp_write(req, rep, &buf, N);
        if w > 0 { sent = w; break; }
        e::sleep(2); guard += 1;
        if guard > 500 { e::log(0x7109); e::exit(1); }
    }
    e::log(0x7108 | ((sent & 0xffff) << 16));
    if sent != N as u64 { e::log(0x710A); e::exit(1); }

    // --- READ: the host echoes the same bytes back; verify them in place. ---
    let mut got = 0usize;
    let mut rguard = 0u64;
    while got < N {
        let want = (N - got) as u64;
        let r = e::tcp_read(req, rep, &buf, want as usize) as usize;
        if r == 0 { e::sleep(2); rguard += 1; if rguard > 2000 { e::log(0x710B); e::exit(1); } continue; }
        // Re-staged at the front by netstack; verify then advance.
        // Snapshot into local memory before verifying: the dataspace is shared with
        // the netstack service, so its contents can change between reads; a client
        // must copy out what it received and validate the copy.
        let mut snap = [0u8; N];
        let r = { let src = buf.as_slice(); let k = core::cmp::min(r, snap.len()); snap[..k].copy_from_slice(&src[..k]); k };
        let mut bad = 0usize;
        for i in 0..r { if snap[i] != pat(got + i) { bad += 1; } }
        if bad != 0 { e::log(0x710C | (((bad & 0xffff) as u64) << 16)); e::exit(1); }
        got += r;
    }
    e::log(0x710D | (((got as u64) & 0xffff) << 16));

    e::tcp_close(req, rep);
    e::log(0x71FF);
    e::exit(0)
}
