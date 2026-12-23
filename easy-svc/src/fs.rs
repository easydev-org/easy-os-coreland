//! The single VFS / filesystem-session wire protocol.
//!
//! Used by `vfsd`, the filesystem servers (`fs-image`, `fs-minix`, `fs-sqfs`)
//! and by clients such as `linuxserver` (unixulator), the image loader in
//! `init`, and `cube_rs`. One protocol, one set of opcodes; implementations
//! only differ in their backing store.
//!
//! Requests are `Call(open_ep)` with a session-request message:
//!   MessageInfo.label = opcode, MR0 = arg, MR1.. = request words;
//!   bulk data travels in a shared frame capability attached as extra cap 0
//!   (the "dataspace"), whose first `SESS_HDR` bytes are the path/filename.
//!
//! Reply: one word (Reply envelope):
//!   ok:  bit63=0, low 63 bits = value (size / count / handle / stat)
//!   err: bit63=1, low 32 bits = errno
//!
//! OP_OPEN_SESSION (0xF000) opens a per-client session: the request carries a
//! Reply-object/extra endpoint capability slot in `caps_or_badges` and on
//! success the server mints a session endpoint capability back.

use crate::proto;

/// Open a per-client session on the OPEN endpoint.
pub const OP_OPEN_SESSION: u32 = 0xF000;
/// Close the session.
pub const OP_CLOSE_SESSION: u32 = 0xF001;

/// Filesystem operations (same opcodes in every fs server and client).
pub const OP_READ: u32 = 0x53;
pub const OP_WRITE: u32 = 0x54;
pub const OP_CLOSE: u32 = 0x55;
pub const OP_STAT: u32 = 0x56;
pub const OP_SIZE: u32 = 0x52;
pub const OP_OPEN_READ: u32 = 0x51;
pub const OP_SET_ROOT: u32 = 0x50;
pub const OP_READDIR: u32 = 0x59;
pub const OP_READLINK: u32 = 0x5A;
pub const OP_READ_AT: u32 = 0x5B;
pub const OP_MKDIR: u32 = 0x5C;
pub const OP_UNLINK: u32 = 0x5D;
pub const OP_RENAME: u32 = 0x5E;
pub const OP_TRUNCATE: u32 = 0x5F;

/// Bytes reserved at the start of a buffer for the path/filename header.
pub const SESS_HDR: usize = 256;

/// Encode a STAT reply word from `(kind, size)`: kind 0=file 1=dir 2=symlink.
#[inline]
pub const fn stat_word(kind: u8, size: u64) -> u64 {
    let k = (kind as u64 & 3) << proto::STAT_KIND_SHIFT;
    let dir = if kind == 1 { proto::STAT_DIR } else { 0 };
    k | dir | (size & 0x0fff_ffff_ffff_ffff)
}

/// Decode a STAT reply word into `(kind, size)`.
#[inline]
pub const fn decode_stat(word: u64) -> (u8, u64) {
    let kind = ((word >> proto::STAT_KIND_SHIFT) & 3) as u8;
    let kind = if kind == 0 && (word & proto::STAT_DIR) != 0 { 1 } else { kind };
    (kind, word & 0x0fff_ffff_ffff_ffff)
}
