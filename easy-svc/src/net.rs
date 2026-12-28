//! TCP session protocol shared by `netstack` and its clients.
//!
//! A client opens a TCP terminal on the netstack request endpoint. Every
//! request is a `Call` with one-word `Reply` envelope:
//!
//! ```text
//! OP_CONNECT (1): word0 = port, word1 = IPv4 (little-endian bytes) -> handle
//! OP_LISTEN  (2): word0 = port                                    -> handle
//! OP_STATE   (3): word0 = handle -> 1 established, 2 listening, 0 other
//! OP_READ    (4): word0 = handle, word1 = length, cap0 = data Frame -> bytes read
//! OP_WRITE   (5): word0 = handle, word1 = length, cap0 = data Frame -> bytes written
//! OP_CLOSE   (6): word0 = handle -> 0
//! OP_SHUTDOWN(7): word0 = handle -> 0 (send FIN, keep receiving)
//! OP_IDLE    (8): -> 0 (drive the interface/socket timers)
//! ```
//!
//! Bulk bytes travel as an seL4 Frame capability (extra cap, installed into the
//! server receive slot); the server maps it with `Page_Map` and uses its own
//! virtual address. Policy (per-zone ACL, port publish, quotas) belongs to
//! userland zone managers, not to this coreland protocol.

pub const OP_CONNECT: u32 = 1;
pub const OP_LISTEN: u32 = 2;
pub const OP_STATE: u32 = 3;
pub const OP_READ: u32 = 4;
pub const OP_WRITE: u32 = 5;
pub const OP_CLOSE: u32 = 6;
pub const OP_SHUTDOWN: u32 = 7;
pub const OP_IDLE: u32 = 8;
/// Configure a client's policy: word0 = client badge, word1 = flags (bit0 =
/// ACL enabled), word2 = concurrent-connect quota (0 = unlimited), word3.. =
/// packed rules (`pack_rule(port, remote_octet, is_listen)`). Only reachable
/// through a badged admin cap (`Grant` required); default policy allows all.
pub const OP_POLICY_SET: u32 = 9;
/// Query policy stats: word0 = badge -> active | quota<<32 | denied<<48.
pub const OP_POLICY_GET: u32 = 10;

/// Maximum number of concurrent TCP terminal sockets in one netstack server.
pub const MAX_SOCKETS: usize = 16;

#[inline]
pub const fn state_word(established: bool, listening: bool) -> u64 {
    if established { 1 } else if listening { 2 } else { 0 }
}


// ---------------------------------------------------------------------------
// Typed client over `IF_NET_REQ` (netstack)
// ---------------------------------------------------------------------------

use crate::errno;
use crate::session::Reply;
use easyrt::safe::{Endpoint, Frame, MappedFrame};

/// Typed client over a `netstack` request endpoint capability.
pub struct NetClient {
    ep: Endpoint,
}

impl NetClient {
    /// Wrap the endpoint granted for `IF_NET_REQ`.
    pub fn new(ep: Endpoint) -> NetClient { NetClient { ep } }

    /// Borrow a netstack endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<NetClient, u32> {
        Endpoint::borrow_slot(slot).map(NetClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        decode(self.ep.call(op as u64, words))
    }

    /// Open a TCP connection to IPv4 `ip` (bytes in host order as in the
    /// protocol: `[a,b,c,d]` -> little-endian word) on `port`. Returns the
    /// session handle (0 when the connect was refused).
    pub fn connect(&self, port: u16, ip: [u8; 4]) -> Result<u32, u32> {
        let ipw = u32::from_le_bytes(ip) as u64;
        self.call(OP_CONNECT, &[port as u64, ipw]).map(|v| v as u32)
    }

    /// Listen on `port`; returns the session handle.
    pub fn listen(&self, port: u16) -> Result<u32, u32> {
        self.call(OP_LISTEN, &[port as u64]).map(|v| v as u32)
    }

    /// Connection state word: 1 established, 2 listening, 0 other.
    pub fn state(&self, handle: u32) -> Result<u64, u32> {
        self.call(OP_STATE, &[handle as u64])
    }

    /// Read up to `len` bytes into the caller-owned Frame buffer. The caller
    /// must map the frame read/write and read the returned bytes from it.
    pub fn read(&self, handle: u32, frame: &Frame, len: usize) -> Result<usize, u32> {
        decode(self.ep.call_with_caps(OP_READ as u64, &[handle as u64, len as u64], &[frame.slot()]))
            .map(|v| v as usize)
    }

    /// Write up to `len` bytes from the caller-owned Frame buffer.
    pub fn write(&self, handle: u32, frame: &Frame, len: usize) -> Result<usize, u32> {
        decode(self.ep.call_with_caps(OP_WRITE as u64, &[handle as u64, len as u64], &[frame.slot()]))
            .map(|v| v as usize)
    }

    /// Send FIN while keeping the receive side open.
    pub fn shutdown(&self, handle: u32) -> Result<(), u32> {
        self.call(OP_SHUTDOWN, &[handle as u64]).map(|_| ())
    }

    /// Close the session and release the handle.
    pub fn close(&self, handle: u32) -> Result<(), u32> {
        self.call(OP_CLOSE, &[handle as u64]).map(|_| ())
    }

    /// Drive stack/socket timers without a socket op.
    pub fn idle(&self) -> Result<(), u32> {
        self.call(OP_IDLE, &[]).map(|_| ())
    }
}

/// A live TCP terminal on a [`NetClient`]: remembers the handle and exposes
/// read/write over a mapped caller buffer.
pub struct TcpSession<'a> {
    client: &'a NetClient,
    handle: u32,
}

impl<'a> TcpSession<'a> {
    /// Connect to `ip:port`; fails with `ECONNREFUSED` when the stack rejects
    /// the connect (handle 0).
    pub fn connect(client: &'a NetClient, port: u16, ip: [u8; 4]) -> Result<TcpSession<'a>, u32> {
        let handle = client.connect(port, ip)?;
        if handle == 0 { Err(errno::EINVAL) } else { Ok(TcpSession { client, handle }) }
    }

    /// Wrap an existing handle returned by [`NetClient::connect`] or
    /// [`NetClient::listen`].
    pub fn from_handle(client: &'a NetClient, handle: u32) -> TcpSession<'a> {
        TcpSession { client, handle }
    }

    pub fn handle(&self) -> u32 { self.handle }

    /// True when the connection is established.
    pub fn is_established(&self) -> bool {
        matches!(self.client.state(self.handle), Ok(1))
    }

    /// True when the socket is listening.
    pub fn is_listening(&self) -> bool {
        matches!(self.client.state(self.handle), Ok(2))
    }

    pub fn state(&self) -> Result<u64, u32> { self.client.state(self.handle) }

    /// Read into the mapped Frame buffer; returns the byte count and exposes
    /// the received bytes through `buf.bytes()[..n]`.
    pub fn read(&self, buf: &MappedFrame, len: usize) -> Result<usize, u32> {
        self.client.read(self.handle, buf.frame_cap(), len)
    }

    /// Write from the mapped Frame buffer.
    pub fn write(&self, buf: &MappedFrame, len: usize) -> Result<usize, u32> {
        self.client.write(self.handle, buf.frame_cap(), len)
    }

    /// Send FIN (keep receiving).
    pub fn shutdown(&self) -> Result<(), u32> { self.client.shutdown(self.handle) }

    /// Close the session.
    pub fn close(self) -> Result<(), u32> { self.client.close(self.handle) }
}

/// Policy management client over a badged admin cap on the netstack endpoint.
/// The cap must be minted with `Grant` so the request carries the badge that
/// identifies the policy manager (netstack treats unwrapped badged caps as
/// policy authority; plain clients never see this control plane).
pub struct NetPolicyClient {
    ep: Endpoint,
    badge: u64,
}

impl NetPolicyClient {
    /// Wrap a badged admin endpoint capability with its expected badge.
    pub fn new(ep: Endpoint, badge: u64) -> NetPolicyClient { NetPolicyClient { ep, badge } }

    /// Borrow a policy endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64, badge: u64) -> Result<NetPolicyClient, u32> {
        Endpoint::borrow_slot(slot).map(|e| NetPolicyClient::new(e, badge)).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = if self.badge != 0 {
            self.ep.call_with_caps(op as u64, words, &[self.ep.slot()])
        } else {
            self.ep.call(op as u64, words)
        };
        decode(m)
    }

    /// Install a client policy for `badge`: `acl_enabled`, concurrent quota
    /// (0 = unlimited), and up to 8 packed rules.
    pub fn set(&self, badge: u64, acl_enabled: bool, quota: u32, rules: &[u64]) -> Result<(), u32> {
        let mut w = [0u64; 11];
        w[0] = badge;
        w[1] = if acl_enabled { 1 } else { 0 };
        w[2] = quota as u64;
        let n = rules.len().min(8);
        for i in 0..n { w[3 + i] = rules[i]; }
        self.call(OP_POLICY_SET, &w[..3 + n]).map(|_| ())
    }

    /// Clear a client's policy (back to default allow-all).
    pub fn clear(&self, badge: u64) -> Result<(), u32> {
        self.call(OP_POLICY_SET, &[badge, 0, 0]).map(|_| ())
    }

    /// Query `(active, quota, denied)` stats for `badge`.
    pub fn stats(&self, badge: u64) -> Result<(u32, u32, u64), u32> {
        self.call(OP_POLICY_GET, &[badge]).map(|v| {
            ((v & 0xffff) as u32, ((v >> 16) & 0xffff) as u32, v >> 32)
        })
    }
}

/// Pack one ACL rule for [`NetPolicyClient::set`]:
/// `port` (0 = any), `remote_octet` (0 = any), `is_listen`.
pub const fn pack_rule(port: u16, remote_octet: u8, is_listen: bool) -> u64 {
    (port as u64) | ((remote_octet as u64) << 16) | ((is_listen as u64) << 24)
}

fn decode(m: easyrt::safe::Message) -> Result<u64, u32> {
    let r = Reply(m.word(0));
    if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
}

#[cfg(test)]
mod keystest {
    use super::*;

    #[test]
    fn opcodes_are_stable() {
        assert_eq!(OP_CONNECT, 1);
        assert_eq!(OP_LISTEN, 2);
        assert_eq!(OP_STATE, 3);
        assert_eq!(OP_READ, 4);
        assert_eq!(OP_WRITE, 5);
        assert_eq!(OP_CLOSE, 6);
        assert_eq!(OP_SHUTDOWN, 7);
        assert_eq!(OP_IDLE, 8);
        assert_eq!(OP_POLICY_SET, 9);
        assert_eq!(OP_POLICY_GET, 10);
        assert_eq!(state_word(true, false), 1);
        assert_eq!(state_word(false, true), 2);
        assert_eq!(state_word(false, false), 0);
    }

    #[test]
    fn policy_rule_pack() {
        let w = pack_rule(8080, 10, true);
        assert_eq!(w & 0xffff, 8080);
        assert_eq!((w >> 16) & 0xff, 10);
        assert_eq!((w >> 24) & 1, 1);
        let w2 = pack_rule(443, 0, false);
        assert_eq!((w2 >> 24) & 1, 0);
    }

    #[test]
    fn ipv4_word_is_ip_byte_order() {
        let ipw = u32::from_le_bytes([10, 0, 2, 2]);
        assert_eq!(ipw as u64, 0x0202_000a);
        let p = 80u16;
        assert_eq!(p as u64, 80);
    }
}
