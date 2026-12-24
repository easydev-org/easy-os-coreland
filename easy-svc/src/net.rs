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

/// Maximum number of concurrent TCP terminal sockets in one netstack server.
pub const MAX_SOCKETS: usize = 16;

#[inline]
pub const fn state_word(established: bool, listening: bool) -> u64 {
    if established { 1 } else if listening { 2 } else { 0 }
}
