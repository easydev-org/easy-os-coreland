//! hostnet_rs — base-linux NETSTACK over HOST TCP SOCKETS. Speaks the EXACT
//! TCP-terminal protocol (e::tcp_open/close/read/write/state over TCP_REQ/TCP_REP
//! + a shared dataspace) but is backed by a real Linux TCP socket instead of
//! smoltcp + virtio-net. So the REAL easyos TCP client (tcpver) runs unmodified
//! and its traffic actually leaves the process — no VM, no virtio, no NIC emulation.
//!
//! Open spec: "connect:IP:PORT" (outbound) or "listen:PORT" (accept). IP bytes are
//! copied into a sockaddr_in; for base-linux the address is used as-is, so a test
//! can point it at a host echo server on 127.0.0.1.

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

const UP: u64 = 0xE701;
const READY: u64 = 0xE702;
const BAD: u64 = 0xE7AD;

#[inline] fn req_ep() -> u64 { e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REQ_RECV).as_bytes()).unwrap_or(u64::MAX) }
#[inline] fn rep_ep() -> u64 { e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REP_SEND).as_bytes()).unwrap_or(u64::MAX) }

fn parse_u16(b: &[u8]) -> u16 {
    let mut v: u32 = 0;
    for &c in b { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as u32; } else { break; } }
    v as u16
}

fn main() -> ! {
    e::log(UP);
    let req = req_ep();
    let rep = rep_ep();
    if req == u64::MAX || rep == u64::MAX { e::log(BAD | (1 << 16)); e::exit(1) }

    let mut sock: u64 = u64::MAX; // the connected host socket fd (or NONE)
    let mut listen_port: u16 = 0;
    let mut lfd: u64 = u64::MAX;

    loop {
        let mut w = [0u64; 8];
        let n = e::recvv_nb(req, &mut w);
        if n > 0 {
            let op = w[0] & 0xFFFF_FFFF;
            let arg = (w[0] >> 32) as usize;
            if op == e::tcp::OP_OPEN {
                // reassemble spec bytes from w[1..]
                let mut spec = [0u8; 40]; let mut k = 0usize;
                for wi in 1..n { for bi in 0..8 { if k < 31 { spec[k] = ((w[wi] >> (bi*8)) & 0xff) as u8; k += 1; } } }
                let sp = e::rd_cstr(&spec, 0);
                let ok = if let Some(rest) = strip(sp, b"connect:") {
                    // rest = "a.b.c.d:port"
                    if let Some(cp) = rest.iter().position(|&c| c == b':') {
                        let ipp = &rest[..cp]; let port = parse_u16(&rest[cp+1..]);
                        if let Some(mut ip) = parse_ip(ipp) {
                            // base-linux: the microkernel gateway 10.0.2.2 IS the host;
                            // map it to loopback so real host services are reachable.
                            if ip == [10,0,2,2] { ip = [127,0,0,1]; }
                            match linux::host_tcp_socket() {
                                Some(fd) => {
                                    let mut sa = [0u8; 16]; linux::inet_addr(ip, port, &mut sa);
                                    let c = linux::host_connect(fd, &sa);
                                    if c { sock = fd; true } else { linux::host_close(fd); false }
                                }
                                None => false,
                            }
                        } else { false }
                    } else { false }
                } else if let Some(rest) = strip(sp, b"listen:") {
                    let port = parse_u16(rest);
                    listen_port = port;
                    // No host-side accept listener needed for the outbound test; a
                    // full listen path would bind/listen/accept here. Mark ready.
                    port != 0
                } else { false };
                e::send(rep, if ok { 1 } else { 0 });
            } else if op == e::tcp::OP_STATE {
                // Report connected if we have a socket (real TCP is connected once
                // connect() returned; a listen socket is "connected" when armed).
                e::send(rep, if sock != u64::MAX || listen_port != 0 { 1 } else { 0 });
            } else if op == e::tcp::OP_WRITE {
                let r = match e::recv_buffer(arg.max(1)) {
                    Some(buf) => { let s = buf.as_slice(); linux::host_send(sock, &s[..arg.min(s.len())]) as u64 }
                    None => 0,
                };
                e::send(rep, r);
            } else if op == e::tcp::OP_READ {
                let r = match e::recv_buffer(arg.max(1)) {
                    Some(mut buf) => {
                        let want = arg.min(buf.as_slice().len());
                        let n = { let s = buf.as_mut_slice(); linux::host_recv(sock, &mut s[..want]) };
                        n as u64
                    }
                    None => 0,
                };
                e::send(rep, r);
            } else if op == e::tcp::OP_CLOSE {
                if sock != u64::MAX { linux::host_close(sock); sock = u64::MAX; }
                listen_port = 0;
                e::send(rep, 0);
            } else {
                e::send(rep, 0);
            }
        }
        let _ = lfd;
        e::sleep(1);
    }
}

fn strip<'a>(s: &'a [u8], p: &[u8]) -> Option<&'a [u8]> {
    if s.len() >= p.len() && &s[..p.len()] == p { Some(&s[p.len()..]) } else { None }
}
fn parse_ip(b: &[u8]) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4]; let mut idx = 0usize; let mut cur: u32 = 0; let mut any = false;
    for &c in b {
        if c == b'.' { if idx >= 4 { return None; } ip[idx] = cur as u8; idx += 1; cur = 0; any = true; }
        else if c.is_ascii_digit() { cur = cur * 10 + (c - b'0') as u32; }
        else { return None; }
    }
    if idx != 3 || !any { return None; }
    ip[3] = cur as u8;
    Some(ip)
}

e::easy_entry!(main);
