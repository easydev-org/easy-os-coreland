//! locver — verifies the two-layer zone network model from INSIDE a zone:
//!   - the service only knows its INTERNAL loopback port (env ZONE_LOCAL_PORT,
//!     no ZONE_NET_PORT), listens via listen_local (zone-private 127.x.y.z);
//!   - a second in-zone service can reach it over the zone's loopback
//!     (connect_local): here locver connects to the zone's httpsrv EXTERNAL
//!     published port's INTERNAL 80 and reads its HTML;
//!   - ports not declared/registered are refused on loopback (ACL);
//!   - the internal port is NOT published externally unless the zone fragment
//!     declares net-publish (tested from the host side: port 9000 unreachable).
//!
//! Marker 0x64C1 bits: bit0 env_local, bit1 listen_local_ok, bit2 listen_denied,
//! bit3 connect_local_ok, bit4 connect_denied, bit5 http_body_ok.
#![no_std]
#![no_main]

use easyrt as e;

const UP: u64 = 0x64C0;
const SOP_SHUTDOWN: u32 = 0x7416;

fn read_env(key: &[u8], out: &mut [u8]) -> usize {
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 96];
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

fn has(hay: &[u8], needle: &[u8]) -> bool {
    if needle.len() > hay.len() { return false; }
    for i in 0..=(hay.len() - needle.len()) {
        let mut ok = true;
        for k in 0..needle.len() { if hay[i + k] != needle[k] { ok = false; break; } }
        if ok { return true; }
    }
    false
}

fn main() -> ! {
    e::log(UP);
    // 1) Startup env: only the internal port, never an external port.
    let mut eb = [0u8; 16];
    let en = read_env(b"ZONE_LOCAL_PORT", &mut eb);
    let local_port = if en > 0 { parse_u16(&eb[..en]) } else { 0 };
    let mut nb = [0u8; 16];
    let has_ext_env = read_env(b"ZONE_NET_PORT", &mut nb) > 0;
    let env_local = local_port != 0 && !has_ext_env;
    // Zone name for the expected HTML heading.
    let mut znb = [0u8; 32];
    let znl = read_env(b"ZONE_NAME", &mut znb);
    let mut want = [0u8; 64];
    let mut wl = 0usize;
    for &c in b"<h1>zone " { want[wl] = c; wl += 1; }
    for k in 0..znl {
        let c = znb[k];
        want[wl] = if c >= b'a' && c <= b'z' { c - 32 } else { c };
        wl += 1;
    }
    for &c in b"</h1>" { want[wl] = c; wl += 1; }

    let open_ep = match e::endpoint_named(b"net-open-send") {
        Some(x) => x,
        None => { e::log(UP | 1); e::exit(1); }
    };

    // 2) listen_local on the declared internal port (9000) is allowed; a port
    //    that was never declared (9999) is refused by the loopback ACL.
    let mut listen_ok = false;
    let mut listen_denied = false;
    if let Some(ts) = e::TcpSession::open(open_ep) {
            listen_ok = ts.listen_local(local_port);
            let mut out = [0u64; 1];
        let _ = ts.sess.rpc_v(e::tcp::SOP_LISTEN_LOCAL, &[9999u64], &mut out);
        listen_denied = out[0] == 0;
            ts.close();
        }

    // 3) connect_local to the zone's own httpsrv internal port (80) over the
    //    zone loopback, send a GET, and check the HTML body names the zone.
    let mut connect_ok = false;
    let mut http_ok = false;
    // The zone httpsrv may still be starting; retry the internal connect until
    // the loopback handshake completes (each fresh session retries).
    let mut attempt = 0u64;
    while attempt < 20 && !connect_ok {
        if let Some(ts) = e::TcpSession::open(open_ep) {
            if ts.connect_local(80) {
                let mut tries = 0u64;
                while !ts.connected() && tries < 150 { e::sleep(1); tries += 1; }
                if ts.connected() {
                    connect_ok = true;
                    let req = b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
            let mut wbuf = match e::SharedBuffer::create(256) { Some(b) => b, None => e::exit(1) };
            for i in 0..req.len() { wbuf.as_mut_slice()[i] = req[i]; }
            let mut sent = 0usize;
            let mut wt = 0u64;
            while sent < req.len() && wt < 500 {
                let w = ts.write(&wbuf) as usize;
                if w > 0 { sent += w; } else { e::sleep(1); wt += 1; }
            }
            let mut rbuf = match e::SharedBuffer::create(2048) { Some(b) => b, None => e::exit(1) };
            let mut got = 0usize;
            let mut rt = 0u64;
            while rt < 500 {
                let r = ts.read(&mut rbuf) as usize;
                if r > 0 { got += r; } else { e::sleep(1); }
                if got >= 4 && has(&rbuf.as_slice()[..core::cmp::min(got, rbuf.as_slice().len())], b"</h1>") { break; }
                rt += 1;
            }
                    let sl = rbuf.as_slice();
                    let lim = core::cmp::min(got, sl.len());
                    http_ok = has(&sl[..lim], &want[..wl]);
                    let _ = ts.sess.rpc_v(SOP_SHUTDOWN, &[], &mut [0u64; 1]);
                }
            }
            ts.close();
        }
        if !connect_ok { e::sleep(10); }
        attempt += 1;
    }
    // 4) connect_local to an undeclared local port (9999) is refused.
    let mut connect_denied = false;
    if let Some(ts) = e::TcpSession::open(open_ep) {
        connect_denied = !ts.connect_local(9999);
        ts.close();
    }

    let bits = (env_local as u64) | ((listen_ok as u64) << 1) | ((listen_denied as u64) << 2)
        | ((connect_ok as u64) << 3) | ((connect_denied as u64) << 4) | ((http_ok as u64) << 5);
    e::log(0x64C1 | (bits << 16));
    e::exit(0)
}

e::easy_entry!(main);
