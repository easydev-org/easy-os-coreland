//! The single VFS / filesystem-session wire protocol.
//!
//! Used by `vfsd`, the filesystem servers (`fs-image`, `fs-minix`, `fs-sqfs`)
//! and by clients such as `linuxserver` (unixulator), the image loader in
//! `init`, and `cube_rs`. One protocol, one set of opcodes; implementations
//! only differ in their backing store.
//!
//! Requests are `Call(ep)` with a session-request message:
//!   MessageInfo.label = opcode, MR0 = arg, MR2 = data frame length;
//!   bulk data travels as an seL4 extra capability: the sender puts the CPtr
//!   of its Frame cap in its IPC buffer `caps[0]` with `extraCaps=1`, and the
//!   kernel installs the cap into the server's single receive slot
//!   (`easy_svc::ipc::RECV_SLOT`). The server maps the Frame with `Page_Map`
//!   into its own VSpace and reads/writes its own mapping; the first
//!   `SESS_HDR` bytes are the path/filename. On reply the server unmaps the
//!   Frame and `session::serve` releases the receive slot.
//!
//! Reply: one word (Reply envelope):
//!   ok:  bit63=0, low 63 bits = value (size / count / handle / stat)
//!   err: bit63=1, low 32 bits = errno
//!
//! Capability transfer follows seL4: `caps_or_badges[i]` only carries a badge
//! for an unwrapped endpoint cap, never a CPtr for an installed cap.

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

// ---------------------------------------------------------------------------
// Paths, backend trait and shared helpers
// ---------------------------------------------------------------------------

/// Maximum canonical path length (including the leading '/').
pub const PATH_MAX: usize = 512;

/// Canonicalize a path relative to the filesystem root: collapse `//`, drop
/// `.`, apply `..` (clamped at the root), always produce an absolute path
/// starting with '/'. Returns the used length, or `None` when too long.
pub fn norm_path(path: &[u8]) -> Option<([u8; PATH_MAX], usize)> {
    let mut out = [0u8; PATH_MAX];
    let mut n = 1usize;
    out[0] = b'/';
    for c in path.split(|&c| c == b'/') {
        if c.is_empty() || c == b"." { continue; }
        if c == b".." {
            while n > 1 && out[n - 1] != b'/' { n -= 1; }
            if n > 1 { n -= 1; }
            continue;
        }
        if n > 1 { if n + 1 > PATH_MAX { return None; } if out[n - 1] != b'/' { out[n] = b'/'; n += 1; } }
        if n + c.len() > PATH_MAX { return None; }
        out[n..n + c.len()].copy_from_slice(c);
        n += c.len();
    }
    Some((out, n))
}

/// Join a canonical root path and a canonical/relative path, giving a canonical
/// absolute path. `path` is interpreted relative to `root` (leading '/' is
/// ignored; `..` is clamped at `root`).
pub fn join_path(root: &[u8], path: &[u8]) -> Option<([u8; PATH_MAX], usize)> {
    let mut out = [0u8; PATH_MAX];
    let mut n = 0usize;
    let base = if root.is_empty() { b"/".as_slice() } else { root };
    let base = if base.len() > PATH_MAX { return None; } else { base };
    out[..base.len()].copy_from_slice(base);
    n = base.len();
    // root floor: we never pop below `n`
    let floor = if n == 1 { 1 } else { n };
    for c in path.split(|&c| c == b'/') {
        if c.is_empty() || c == b"." { continue; }
        if c == b".." {
            while n > 1 && out[n - 1] != b'/' { n -= 1; }
            if n > 1 { n -= 1; }
            if n < floor { n = floor; }
            continue;
        }
        if out[n - 1] != b'/' { if n + 1 > PATH_MAX { return None; } out[n] = b'/'; n += 1; }
        if n + c.len() > PATH_MAX { return None; }
        out[n..n + c.len()].copy_from_slice(c);
        n += c.len();
    }
    Some((out, n))
}

/// Parent directory of a canonical absolute path ("/" for "/a").
pub fn parent(path: &[u8]) -> &[u8] {
    if path.len() <= 1 { return b"/"; }
    match path.iter().rposition(|&c| c == b'/') {
        Some(0) | None => b"/",
        Some(i) => &path[..i],
    }
}

/// Final path component ("name" of "/a/name").
pub fn basename(path: &[u8]) -> &[u8] {
    if path.len() <= 1 { return b"/"; }
    match path.iter().rposition(|&c| c == b'/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// Entry kinds shared by all filesystem backends and STAT replies.
pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_SYMLINK: u8 = 2;
pub const KIND_WHITEOUT: u8 = 3;

/// A filesystem backend: the minimal set of operations a lower filesystem
/// (`fs-image`, `fs-minix`, `fs-sqfs`) or an overlay (`vfsd`) implements.
/// Paths are canonical absolute paths ("/etc/hosts"). Read-only backends keep
/// the default mutating methods returning `EROFS`.
pub trait Lower {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32>;
    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32>;
    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32>;
    /// Writes `[kind u8][name_len u8][name]*` records into `out`; returns bytes.
    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32>;
    fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
        let _ = (path, off, data);
        Err(crate::errno::EROFS)
    }
    fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
        let _ = (path, len);
        Err(crate::errno::EROFS)
    }
    fn mkdir(&mut self, path: &[u8]) -> Result<(), u32> {
        let _ = path;
        Err(crate::errno::EROFS)
    }
    fn unlink(&mut self, path: &[u8]) -> Result<(), u32> {
        let _ = path;
        Err(crate::errno::EROFS)
    }
    fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), u32> {
        let _ = (from, to);
        Err(crate::errno::EROFS)
    }
}

/// Copy a NUL-terminated path out of a session frame buffer.
pub fn cstr(buf: &[u8]) -> &[u8] {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..n]
}
