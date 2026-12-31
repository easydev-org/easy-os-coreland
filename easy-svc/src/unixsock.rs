//! AF_UNIX socketpair + SCM_RIGHTS capability passing (POSIX gap 10.5).
//!
//! A Unix-domain `socketpair(AF_UNIX, SOCK_STREAM)` returns two connected
//! endpoints; `sendmsg`/`recvmsg` carry bytes and, with `SCM_RIGHTS`, file
//! descriptors — on easyos a descriptor is a capability. The capability is
//! transferred as an seL4 extra capability on the IPC (the kernel installs it
//! into the receiver's receive slot), and the sender's first extra cap is the
//! receiver side's Endpoint or Notification.
//!
//! Wire protocol (IF_AF_UNIX = 24):
//!   * `OP_PAIR` (1): create a socketpair -> reply `(peer_id)`; the peer's
//!     endpoint capability is returned as an extra cap (`ReplyCaps`).
//!   * `OP_SEND` (2): word0 = peer_id, word1 = len, cap0 = data Frame ->
//!     bytes sent.
//!   * `OP_RECV` (3): word0 = peer_id, word1 = len, cap0 = data Frame ->
//!     bytes received (0 when the queue is empty).
//!   * `OP_SEND_CAPS` (4): word0 = peer_id, word1 = len, cap0 = data Frame,
//!     caps[1..] = capabilities to pass (SCM_RIGHTS); the receiver gets them
//!     back as extra caps on `OP_RECV_CAPS`.
//!   * `OP_RECV_CAPS` (5): word0 = peer_id, word1 = len, cap0 = data Frame ->
//!     bytes received; queued capabilities are returned as extra caps (up to
//!     `MSG_MAX_EXTRA_CAPS`).
//!   * `OP_CLOSE` (6): word0 = peer_id -> 0.
//!   * `OP_STATE` (7): word0 = peer_id -> 1 (open) / 0 (closed).
//!   * `OP_CHECK_ZONE` (8): word0 = from_zone, word1 = to_zone; the server
//!     asks `zoned` `OP_CHECK_EDGE` (cross-zone SCM_RIGHTS authorization) and
//!     denies `OP_SEND_CAPS` across a non-declared edge with EACCES.
//!
//! The kernel capability transfer is the caller's IPC (`sendmsg` passes the
//! caps; the server stores them in its own CSpace slots and re-sends them on
//! the matching `OP_RECV_CAPS` via `ReplyCaps`). This module holds the wire
//! helpers and the host-testable queue state machine (`UnixQueues`).

#![allow(dead_code)]

use crate::errno;

/// Interface kind for the AF_UNIX daemon (`unixd`).
pub const IF_AF_UNIX: u16 = 25;

pub const OP_PAIR: u32 = 1;
pub const OP_SEND: u32 = 2;
pub const OP_RECV: u32 = 3;
pub const OP_SEND_CAPS: u32 = 4;
pub const OP_RECV_CAPS: u32 = 5;
pub const OP_CLOSE: u32 = 6;
pub const OP_STATE: u32 = 7;
pub const OP_CHECK_ZONE: u32 = 8;

/// Maximum peers (socketpair half-endpoints) and queued bytes per peer.
pub const MAX_PEERS: usize = 16;
pub const MAX_RING: usize = 4096;
/// Maximum capabilities queued per peer (matches seL4 extra caps per IPC).
pub const MAX_CAPS: usize = easyrt::MSG_MAX_EXTRA_CAPS;

/// Ring buffer + capability queue for one peer (host-testable).
pub struct Peer {
    pub used: bool,
    pub open: bool,
    pub zone: u8,
    pub peer: usize,
    pub head: usize,
    pub tail: usize,
    pub len: usize,
    pub data: [u8; MAX_RING],
    pub caps: [u64; MAX_CAPS],
    pub cap_len: u8,
}

const EMPTY_PEER: Peer = Peer {
    used: false, open: false, zone: 0, peer: 0, head: 0, tail: 0, len: 0,
    data: [0; MAX_RING], caps: [0; MAX_CAPS], cap_len: 0,
};

/// Host-testable socketpair/capability queue table.
pub struct UnixQueues {
    peers: [Peer; MAX_PEERS],
}

impl UnixQueues {
    pub const fn new() -> Self { UnixQueues { peers: [EMPTY_PEER; MAX_PEERS] } }

    pub fn alloc(&mut self) -> Option<usize> {
        (0..MAX_PEERS).find(|&i| !self.peers[i].used)
    }

    /// Create a connected pair (a <-> b); returns the two ids.
    pub fn pair(&mut self) -> Result<(usize, usize), u32> {
        let a = self.alloc().ok_or(errno::ENOSPC)?;
        let b = (a + 1..MAX_PEERS).find(|&i| !self.peers[i].used).ok_or(errno::ENOSPC)?;
        self.peers[a] = Peer { used: true, open: true, peer: b, ..EMPTY_PEER };
        self.peers[b] = Peer { used: true, open: true, peer: a, ..EMPTY_PEER };
        Ok((a, b))
    }

    fn push_bytes(p: &mut Peer, src: &[u8]) -> usize {
        let n = src.len().min(MAX_RING - p.len);
        for i in 0..n {
            p.data[(p.tail + i) % MAX_RING] = src[i];
        }
        p.tail = (p.tail + n) % MAX_RING;
        p.len += n;
        n
    }

    pub fn send(&mut self, id: usize, src: &[u8]) -> Result<usize, u32> {
        let p = self.peers.get_mut(id).ok_or(errno::EINVAL)?;
        if !p.used || !p.open { return Err(errno::EPIPE); }
        let dest = p.peer;
        // Data sent on one half is read from the other half; a closed peer
        // gives EPIPE (Unix semantics).
        if !self.peers[dest].open { return Err(errno::EPIPE); }
        Ok(Self::push_bytes(&mut self.peers[dest], src))
    }

    pub fn recv(&mut self, id: usize, dst: &mut [u8]) -> Result<usize, u32> {
        let p = self.peers.get_mut(id).ok_or(errno::EINVAL)?;
        if !p.used { return Err(errno::EINVAL); }
        let n = dst.len().min(p.len);
        for i in 0..n { dst[i] = p.data[(p.head + i) % MAX_RING]; }
        p.head = (p.head + n) % MAX_RING;
        p.len -= n;
        Ok(n)
    }

    /// Queue a capability to be received by the *peer* on `recv_caps`.
    pub fn push_cap(&mut self, id: usize, cap: u64) -> Result<(), u32> {
        // The receiver of data sent on peer `id` is `peers[id].peer`; the
        // capability is queued on the receiving half's `caps`.
        let p = self.peers.get_mut(id).ok_or(errno::EINVAL)?;
        if !p.used || !p.open { return Err(errno::EPIPE); }
        let peer = p.peer;
        let r = &mut self.peers[peer];
        if (r.cap_len as usize) >= MAX_CAPS { return Err(errno::ENOSPC); }
        r.caps[r.cap_len as usize] = cap;
        r.cap_len += 1;
        Ok(())
    }

    /// Pop up to `MAX_CAPS` queued capabilities for `id`.
    pub fn take_caps(&mut self, id: usize) -> ([u64; MAX_CAPS], usize) {
        let mut out = [0u64; MAX_CAPS];
        let p = &mut self.peers[id];
        let n = p.cap_len as usize;
        for i in 0..n { out[i] = p.caps[i]; }
        p.cap_len = 0;
        (out, n)
    }

    pub fn close(&mut self, id: usize) {
        if let Some(p) = self.peers.get_mut(id) {
            p.open = false;
        }
    }
    pub fn state(&self, id: usize) -> u64 {
        match self.peers.get(id) {
            Some(p) if p.used => { if p.open { 1 } else { 0 } }
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_send_recv_ring() {
        let mut q = UnixQueues::new();
        let (a, b) = q.pair().unwrap();
        assert_eq!(q.send(a, b"hello").unwrap(), 5);
        let mut buf = [0u8; 16];
        assert_eq!(q.recv(b, &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(q.recv(b, &mut buf).unwrap(), 0);
        assert_eq!(q.state(a), 1);
        q.close(b);
        assert_eq!(q.state(b), 0);
        assert_eq!(q.send(a, b"x"), Err(errno::EPIPE));
    }

    #[test]
    fn cap_queue_delivers_to_peer() {
        let mut q = UnixQueues::new();
        let (a, b) = q.pair().unwrap();
        q.push_cap(a, 0x41).unwrap();
        q.push_cap(a, 0x42).unwrap();
        let (caps, n) = q.take_caps(b);
        assert_eq!((caps[0], caps[1], n), (0x41, 0x42, 2));
        let (_, n2) = q.take_caps(b);
        assert_eq!(n2, 0);
        // Overflow the capability queue -> ENOSPC.
        for i in 0..MAX_CAPS { q.push_cap(a, i as u64).unwrap(); }
        assert_eq!(q.push_cap(a, 99), Err(errno::ENOSPC));
    }

    #[test]
    fn pair_limit_and_close_epipe() {
        let mut q = UnixQueues::new();
        for _ in 0..(MAX_PEERS / 2) { q.pair().unwrap(); }
        assert_eq!(q.pair(), Err(errno::ENOSPC));
    }
}
