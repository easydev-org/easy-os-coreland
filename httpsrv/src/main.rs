//! httpsrv — a tiny HTTP/1.1 server that runs inside a zone.
//!
//! Gets from its zone manager: a badged `net-open-send` cap, a badged
//! `fs-open-send` cap and a startup page with `ZONE_NAME=<zone>`,
//! `ZONE_LOCAL_PORT=<port>` and `ZONE_FS_ROOT=/z/<zone>`. It opens a per-session
//! TCP terminal on netstack and listens on its INTERNAL loopback port
//! (127.x.y.z, private to the zone); the zone fragment's `net-publish` mapping
//! (decided by the zone, not by this service) decides whether/where that port
//! is exposed externally. Every request is answered with the zone's own
//! `/index.html` (read from its zone-rooted fs session), or a generated page
//! naming the zone when no file exists.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;

const UP: u64 = 0x64A0;
const SOP_SHUTDOWN: u32 = 0x7416;

fn mark(step: u64) {
    e::log(UP | (step << 16));
}

fn read_env(key: &[u8], out: &mut [u8]) -> usize {
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 128];
        let n = e::startup_env(i, &mut tmp);
        let v = &tmp[..n];
        if v.len() > key.len() && &v[..key.len()] == key && v[key.len()] == b'=' {
            let p = &v[key.len() + 1..];
            let m = core::cmp::min(p.len(), out.len());
            out[..m].copy_from_slice(&p[..m]);
            return m;
        }
    }
    0
}

fn parse_u16(b: &[u8]) -> u16 {
    let mut v: u32 = 0;
    for &c in b {
        if c.is_ascii_digit() { v = v * 10 + (c - b'0') as u32; } else { break; }
    }
    v as u16
}

fn put_dec(mut v: u32, out: &mut [u8]) -> usize {
    let mut d = [0u8; 10];
    let mut i = 10usize;
    if v == 0 { i -= 1; d[i] = b'0'; }
    while v > 0 { i -= 1; d[i] = b'0' + (v % 10) as u8; v /= 10; }
    let n = 10 - i;
    for k in 0..n { out[k] = d[i + k]; }
    n
}

fn build_default_body(zone: &[u8], body: &mut [u8]) -> usize {
    let mut l = 0usize;
    for &c in b"<!doctype html>\n<html><body><h1>hello from zone " { body[l] = c; l += 1; }
    for &c in zone { body[l] = c; l += 1; }
    for &c in b"</h1>\n<p>served by easyos ring-3 httpsrv</p>\n</body></html>\n" { body[l] = c; l += 1; }
    l
}

fn main() -> ! {
    mark(0);
    let mut zbuf = [0u8; 32];
    let zn = read_env(b"ZONE_NAME", &mut zbuf);
    let zone = &zbuf[..zn];
    let mut ebuf = [0u8; 16];
    let mut en = read_env(b"ZONE_LOCAL_PORT", &mut ebuf);
    let local_only = en > 0;
    if en == 0 {
        // Legacy flag: zones that still publish an explicit external port.
        en = read_env(b"ZONE_NET_PORT", &mut ebuf);
    }
    let port = if en > 0 { parse_u16(&ebuf[..en]) } else { 8080 };

    // Prefer the zone's own /index.html from its rooted fs view, if granted.
    let mut body = [0u8; 4096];
    let mut bl = 0usize;
    let mut root = [0u8; 64];
    let rl = read_env(b"ZONE_FS_ROOT", &mut root);
    let mut loaded = false;
    if rl > 0 {
        if let Some(fs) = e::endpoint_named(b"fs-open-send") {
            mark(10);
            if let Some(sess) = e::FsSession::open_root(fs, &root[..rl]) {
                mark(11);
                if let Ok((buf, n)) = sess.try_read_all(b"/index.html") {
                    let sl = buf.as_slice();
                    let m = core::cmp::min(n, sl.len());
                    for i in 0..m { body[i] = sl[i]; }
                    bl = m;
                    loaded = true;
                    mark(12);
                } else { mark(13); }
            } else { mark(14); }
        } else { mark(15); }
    }
    if !loaded { bl = build_default_body(zone, &mut body); }

    let open_ep = match e::endpoint_named(b"net-open-send") {
        Some(x) => x,
        None => { e::log(UP | 1); e::exit(1) }
    };
    mark(2);
    let ts = match e::TcpSession::open(open_ep) {
        Some(t) => t,
        None => { e::log(0x64A2); e::exit(1) }
    };
    mark(3);
    let ok = if local_only { ts.listen_local(port) } else { ts.listen(port) };
    mark(if ok { 4 } else { 5 });
    if !ok { e::exit(1); }

    let hdr = b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nContent-Length: ";
    let mut resp = [0u8; 8192];
    let mut rl2 = 0usize;
    for &c in hdr { resp[rl2] = c; rl2 += 1; }
    let mut num = [0u8; 10];
    let nn = put_dec(bl as u32, &mut num);
    for k in 0..nn { resp[rl2] = num[k]; rl2 += 1; }
    for &c in b"\r\n\r\n" { resp[rl2] = c; rl2 += 1; }
    for i in 0..bl { resp[rl2] = body[i]; rl2 += 1; }

    let mut rbuf = match e::SharedBuffer::create(2048) { Some(b) => b, None => e::exit(1) };
    let mut wbuf = match e::SharedBuffer::create(rl2) { Some(b) => b, None => e::exit(1) };
    for i in 0..rl2 { wbuf.as_mut_slice()[i] = resp[i]; }

    loop {
        while !ts.connected() { e::sleep(1); }
        // Read the request until end of headers (best effort; any path/body).
        let mut got = 0usize;
        let mut tries = 0u64;
        while tries < 400 {
            let r = ts.read(&mut rbuf) as usize;
            if r > 0 { got += r; } else { e::sleep(1); }
            let sl = rbuf.as_slice();
            let lim = core::cmp::min(got, sl.len());
            let mut seen = false;
            if lim >= 4 {
                let mut i = 0;
                while i + 3 < lim {
                    if sl[i] == b'\r' && sl[i+1] == b'\n' && sl[i+2] == b'\r' && sl[i+3] == b'\n' { seen = true; break; }
                    i += 1;
                }
            }
            if seen || got >= 1024 { break; }
            tries += 1;
        }
        let mut sent = 0usize;
        let mut wg = 0u64;
        while sent < rl2 {
            let w = ts.write(&wbuf) as usize;
            if w > 0 { sent += w; }
            else { e::sleep(1); wg += 1; if wg > 2000 { break; } }
        }
        // Half-close (FIN after queued data) so clients see the response end.
        let mut out = [0u64; 1];
        let _ = ts.sess.rpc_v(SOP_SHUTDOWN, &[], &mut out);
        let mut quiet = 0u64;
        while quiet < 5 { if !ts.connected() { quiet += 1; } else { quiet = 0; } e::sleep(1); }
    }
}

e::easy_entry!(main);
