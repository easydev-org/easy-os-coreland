//! unixd — AF_UNIX socketpair + SCM_RIGHTS capability-passing daemon.
//!
//! Wire protocol: `easy_svc::unixsock` (IF_AF_UNIX = 24).
//!   * OP_PAIR: create a connected pair -> reply peer id (the socketpair
//!     has two ids; clients share them out of band).
//!   * OP_SEND(id, len) + data Frame cap: push bytes to the peer's queue.
//!   * OP_RECV(id, len) + data Frame cap: pop bytes from this id's queue.
//!   * OP_SEND_CAP(id) + extra cap: store the transferred capability in the
//!     server's CSpace and queue its slot for the peer (SCM_RIGHTS).
//!   * OP_RECV_CAP(id): return one queued capability as an seL4 extra cap
//!     (the kernel installs it into the caller's receive slot).
//!   * OP_CLOSE / OP_STATE.
//!   * OP_CHECK_ZONE(from, to): authorize a cross-zone capability transfer
//!     through `zoned` OP_CHECK_EDGE.
//!
//! Startup caps: [0] own ep, [1] own reply, [2] IF_ZONE_CTL (zone-ctl).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::service::CAP_OWN_EP;
use easy_svc::unixsock;
use easy_svc::{caps, errno, ipc, session, startup, Request, Server};
use easy_svc::zone;

const MAX_PEERS: usize = 16;
const RING: usize = 1024;
const MAX_CAPS: usize = 3;

struct Peer {
    used: bool,
    open: bool,
    peer: usize,
    head: usize,
    tail: usize,
    len: usize,
    data: [u8; RING],
    caps: [u64; MAX_CAPS],
    cap_len: u8,
}
const EMPTY: Peer = Peer { used: false, open: false, peer: 0, head: 0, tail: 0, len: 0,
    data: [0; RING], caps: [0; MAX_CAPS], cap_len: 0 };

struct UnixSrv {
    peers: [Peer; MAX_PEERS],
    zone_ep: u64,
}

impl UnixSrv {
    fn alloc(&self) -> Option<usize> { (0..MAX_PEERS).find(|&i| !self.peers[i].used) }

    fn pair(&mut self) -> Result<(usize, usize), u32> {
        let a = self.alloc().ok_or(errno::ENOSPC)?;
        let b = (a + 1..MAX_PEERS).find(|&i| !self.peers[i].used).ok_or(errno::ENOSPC)?;
        self.peers[a] = Peer { used: true, open: true, peer: b, ..EMPTY };
        self.peers[b] = Peer { used: true, open: true, peer: a, ..EMPTY };
        Ok((a, b))
    }

    fn check_zone(&self, from: u64, to: u64) -> u64 {
        if self.zone_ep == 0 { return 0; }
        let m = unsafe { ipc::call(self.zone_ep, zone::OP_CHECK_EDGE as u64, &[from, to], &[]) };
        let r = session::Reply(m.get(0));
        if r.is_err() { 0 } else { r.value() }
    }
}

impl Server for UnixSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            unixsock::OP_PAIR => match self.pair() {
                Ok((a, b)) => Ok(a as u64 | ((b as u64) << 32)),
                Err(er) => Err(er),
            },
            unixsock::OP_SEND => {
                let id = req.word(0) as usize;
                let len = req.word(1) as usize;
                if id >= MAX_PEERS || !self.peers[id].used || !self.peers[id].open { return session::Action::Reply(session::reply_result(Err(errno::EPIPE))); }
                let dest = self.peers[id].peer;
                if !self.peers[dest].open { return session::Action::Reply(session::reply_result(Err(errno::EPIPE))); }
                let mut got = 0usize;
                unsafe {
                    match ipc::with_recv_frame(&req, false, |va| {
                        let src = core::slice::from_raw_parts(va as *const u8, len.min(RING));
                        let p = &mut self.peers[dest];
                        let n = src.len().min(RING - p.len);
                        for i in 0..n { p.data[(p.tail + i) % RING] = src[i]; }
                        p.tail = (p.tail + n) % RING;
                        p.len += n;
                        n as u64
                    }) {
                        Some(n) => got = n as usize,
                        None => return session::Action::Reply(session::reply_result(Err(errno::EINVAL))),
                    }
                }
                Ok(got as u64)
            }
            unixsock::OP_RECV => {
                let id = req.word(0) as usize;
                let len = req.word(1) as usize;
                if id >= MAX_PEERS || !self.peers[id].used { return session::Action::Reply(session::reply_result(Err(errno::EINVAL))); }
                let mut got = 0usize;
                unsafe {
                    match ipc::with_recv_frame(&req, true, |va| {
                        let dst = core::slice::from_raw_parts_mut(va as *mut u8, len.min(RING));
                        let p = &mut self.peers[id];
                        let n = dst.len().min(p.len);
                        for i in 0..n { dst[i] = p.data[(p.head + i) % RING]; }
                        p.head = (p.head + n) % RING;
                        p.len -= n;
                        n as u64
                    }) {
                        Some(n) => got = n as usize,
                        None => return session::Action::Reply(session::reply_result(Err(errno::EINVAL))),
                    }
                }
                Ok(got as u64)
            }
            unixsock::OP_SEND_CAPS => {
                // Send one capability: stored in our CSpace slot, queued on the
                // destination (the peer's) cap queue.
                let id = req.word(0) as usize;
                if id >= MAX_PEERS || !self.peers[id].used || !self.peers[id].open { return session::Action::Reply(session::reply_result(Err(errno::EPIPE))); }
                let dest = self.peers[id].peer;
                let cap = req.cap(0);
                if cap == 0 { return session::Action::Reply(session::reply_result(Err(errno::EINVAL))); }
                if (self.peers[dest].cap_len as usize) >= MAX_CAPS { return session::Action::Reply(session::reply_result(Err(errno::ENOSPC))); }
                // Keep a copy in our own CSpace so we can re-send it later.
                let slot = caps::alloc_slot();
                let rights = e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT;
                if unsafe { e::cnode_copy(slot, e::ROOT_DEPTH as u64, e::SELF_CNODE, cap, e::ROOT_DEPTH as u64, rights, e::SELF_CNODE) }.is_err() {
                    return session::Action::Reply(session::reply_result(Err(errno::ENOSPC)));
                }
                let n = self.peers[dest].cap_len as usize;
                self.peers[dest].caps[n] = slot;
                self.peers[dest].cap_len += 1;
                Ok(1)
            }
            unixsock::OP_RECV_CAPS => {
                let id = req.word(0) as usize;
                if id >= MAX_PEERS || !self.peers[id].used { return session::Action::Reply(session::reply_result(Err(errno::EINVAL))); }
                let mut out = [0u64; MAX_CAPS];
                let mut n = 0usize;
                {
                    let p = &mut self.peers[id];
                    n = p.cap_len as usize;
                    for i in 0..n { out[i] = p.caps[i]; p.caps[i] = 0; }
                    p.cap_len = 0;
                }
                if n == 0 { return session::Action::Reply(session::Reply::ok(0)); }
                let mut caps_out = [0u64; e::MSG_MAX_EXTRA_CAPS];
                let m = n.min(e::MSG_MAX_EXTRA_CAPS);
                for i in 0..m { caps_out[i] = out[i]; }
                return session::Action::ReplyCaps(session::Reply::ok(m as u64), caps_out, m);
            }
            unixsock::OP_CLOSE => {
                let id = req.word(0) as usize;
                if id < MAX_PEERS && self.peers[id].used { self.peers[id].open = false; Ok(0) } else { Err(errno::EINVAL) }
            }
            unixsock::OP_STATE => {
                let id = req.word(0) as usize;
                if id < MAX_PEERS && self.peers[id].used { Ok(if self.peers[id].open { 1 } else { 0 }) } else { Ok(0) }
            }
            unixsock::OP_CHECK_ZONE => {
                Ok(self.check_zone(req.word(0), req.word(1)))
            }
            _ => Err(errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    let zone_ep = startup::cap_slot(2).unwrap_or(0);
    if ep == 0 || rep == 0 {
        e::console_write(b"[unixd] missing caps\n");
        e::exit(1);
    }
    let srv = UnixSrv { peers: [EMPTY; MAX_PEERS], zone_ep };
    session::serve(ep, rep, srv)
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[unixd] panic\n");
    e::exit(127)
}
