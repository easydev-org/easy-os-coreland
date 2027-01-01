//! The single VFS / filesystem-session wire protocol.
//!
//! Used by `vfsd`, the filesystem servers (`fs-image`, `fs-minix`, `fs-sqfs`)
//! and by clients such as `linuxserver` (unixulator), the image loader in
//! `init`, and `easy-os-zone`. One protocol, one set of opcodes; implementations
//! only differ in their backing store.
//!
//! Requests are `Call(ep)` with a session-request message:
//!   MessageInfo.label = opcode
//!   MR0 (word0)       = arg: byte length for READ/READ_AT/READDIR/READLINK/
//!                       WRITE/TRUNCATE, 0 otherwise
//!   MR1 (word1)       = byte offset into the file (READ_AT and WRITE only)
//!   MR2 (word2)       = total data-frame length (SESS_HDR + data capacity)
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
/// Dump the writable overlay as `CUBELAYER1` into the data frame
/// (`data_len` bytes returned; 0 if the frame is too small). Implemented by
/// `vfsd`; other fs servers return ENOSYS. Issue #16.
pub const OP_DUMP_OVERLAY: u32 = 0x60;
/// Create a symbolic link in the writable overlay: path in the SESS_HDR
/// header, target in the data area (`arg` = target length). Issue #22.
pub const OP_SYMLINK: u32 = 0x61;
/// Persist the writable overlay to the backend's persistent filesystem
/// (POSIX gap 10.2: vfsd overlay -> minixfsd/stored). The server serializes
/// its overlay as `CUBELAYER1` and writes it to `path` (data area = path, arg
/// = path length); returns the bytes written. EROFS/ENOSYS when the backend
/// has no persistent fs.
pub const OP_SYNC_OVERLAY: u32 = 0x64;
/// Restore a previously persisted overlay from `path` (data area = path, arg
/// = path length); returns the number of entries replayed.
pub const OP_RESTORE_OVERLAY: u32 = 0x65;
/// File-backed mmap page read (POSIX gap 10.2): path in the header, off in
/// word1; the attached Frame's data area receives one page (zero-padded).
pub const OP_PAGE_GET: u32 = 0x66;
/// File-backed mmap page write-back: path in the header, off in word1, the
/// attached Frame's data area holds `arg` dirty bytes.
pub const OP_PAGE_PUT: u32 = 0x67;
/// Change the permission bits of `path` (word0 = mode, low 9 bits + type
/// preserved by the backend). (P3.13)
pub const OP_CHMOD: u32 = 0x62;
/// Filesystem statistics (P2-5): `word0` selects the field:
/// 0 total data bytes, 1 used data bytes, 2 free data bytes,
/// 3 used entries, 4 max entries, 5 total path bytes, 6 used path bytes.
/// Backends without an overlay return ENOSYS.
pub const OP_STATFS: u32 = 0x68;
/// Advisory file lock (P0-2): path in header, word0 = owner badge, arg =
/// operation (1 = shared lock, 2 = exclusive lock, 3 = unlock). Returns 0
/// when granted, EAGAIN when an incompatible lock is held by another owner.
pub const OP_FLOCK: u32 = 0x69;
/// Overlay quota (P0-2): word0 = field (0 = max data bytes, 1 = max entries),
/// word1 = new limit (0 = unlimited / query). Returns the effective limit.
pub const OP_QUOTA: u32 = 0x6A;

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
    let base = if root.is_empty() { b"/".as_slice() } else { root };
    let base = if base.len() > PATH_MAX { return None; } else { base };
    out[..base.len()].copy_from_slice(base);
    let mut n = base.len();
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
    /// Change the permission bits of `path` (P3.13). Backends that cannot
    /// store modes return EROFS.
    fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), u32> {
        let _ = (path, mode);
        Err(crate::errno::EROFS)
    }
    /// Create a symlink `path -> target` in the writable overlay (issue #22).
    fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<(), u32> {
        let _ = (path, target);
        Err(crate::errno::EROFS)
    }
    /// Export the writable overlay as `CUBELAYER1` (issue #16). Returns
    /// `Some(bytes_written)` when this backend has an overlay (0 when the
    /// buffer is too small), `None` when unsupported (fs servers return ENOSYS).
    fn dump_overlay(&mut self, out: &mut [u8]) -> Option<usize> {
        let _ = out;
        None
    }
    /// Persist the writable overlay to a persistent filesystem at `path`
    /// (POSIX gap 10.2, `OP_SYNC_OVERLAY`). `scratch` is a caller-provided
    /// buffer for the CUBELAYER1 dump. Default: EROFS (read-only backends).
    fn sync_overlay(&mut self, _path: &[u8], _now_ns: u64, _scratch: &mut [u8]) -> Result<usize, u32> {
        Err(crate::errno::EROFS)
    }
    /// Restore a persisted overlay from `path` (`OP_RESTORE_OVERLAY`).
    fn restore_overlay(&mut self, _path: &[u8], _scratch: &mut [u8]) -> Result<usize, u32> {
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
    /// statfs field `field` (see `OP_STATFS`). None when the backend has no
    /// overlay/statistics.
    fn statfs(&self, field: u8) -> Option<u64> {
        let _ = field;
        None
    }
    /// Advisory lock on `path` (P0-2): `op` 1 = shared, 2 = exclusive,
    /// 3 = unlock; `owner` identifies the holder (caller badge). Returns 0
    /// when granted, EAGAIN on conflict. Default: EROFS.
    fn flock(&mut self, path: &[u8], owner: u64, op: u8) -> Result<u64, u32> {
        let _ = (path, owner, op);
        Err(crate::errno::EROFS)
    }
    /// Quota (P0-2): `field` 0 = max data bytes, 1 = max entries; `limit`
    /// 0 = query only. Returns the effective limit (0 = unlimited).
    fn quota(&mut self, field: u8, limit: u64) -> u64 {
        let _ = (field, limit);
        0
    }
    /// Set the modification time of `path` (ns since the epoch). Backends
    /// that do not store mtimes return EROFS. `persist::sync` uses this to
    /// stamp the overlay file with the current time.
    fn set_mtime(&mut self, path: &[u8], _ns: u64) -> Result<(), u32> {
        let _ = path;
        Err(crate::errno::EROFS)
    }
}

#[cfg(test)]
mod persist_tests {
    extern crate alloc;
    use super::*;
    use crate::fs::{Lower, KIND_DIR, KIND_FILE};

    /// Minimal in-memory lower for the persist tests (path -> (kind, data)).
    struct MemFs { files: alloc::vec::Vec<(alloc::vec::Vec<u8>, u8, alloc::vec::Vec<u8>)> }
    impl MemFs {
        fn new() -> Self { MemFs { files: alloc::vec::Vec::new() } }
        fn find(&mut self, p: &[u8]) -> Option<usize> { self.files.iter().position(|(n, _, _)| n.as_slice() == p) }
    }
    impl Lower for MemFs {
        /// Serialize the entries as CUBELAYER1 (enough for the persist test).
        fn dump_overlay(&mut self, out: &mut [u8]) -> Option<usize> {
            let n = self.files.len();
            let mut need = 14usize;
            for (name, _, data) in &self.files { need += 2 + name.len() + 1 + 4 + 4 + data.len(); }
            if need > out.len() { return Some(0); }
            out[0..10].copy_from_slice(b"CUBELAYER1");
            out[10..14].copy_from_slice(&(n as u32).to_le_bytes());
            let mut o = 14usize;
            for (name, kind, data) in &self.files {
                out[o..o + 2].copy_from_slice(&(name.len() as u16).to_le_bytes()); o += 2;
                out[o..o + name.len()].copy_from_slice(name); o += name.len();
                out[o] = *kind; o += 1;
                out[o..o + 4].copy_from_slice(&0o100644u32.to_le_bytes()); o += 4;
                out[o..o + 4].copy_from_slice(&(data.len() as u32).to_le_bytes()); o += 4;
                out[o..o + data.len()].copy_from_slice(data); o += data.len();
            }
            Some(o)
        }
        fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
            match self.find(path) { Some(i) => Ok((self.files[i].1, self.files[i].2.len() as u64)), None => Err(crate::errno::ENOENT) }
        }
        fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
            let i = self.find(path).ok_or(crate::errno::ENOENT)?;
            let d = &self.files[i].2;
            if off >= d.len() { return Ok(0); }
            let n = (d.len() - off).min(out.len());
            out[..n].copy_from_slice(&d[off..off + n]);
            Ok(n)
        }
        fn readlink(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(crate::errno::EINVAL) }
        fn readdir(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Ok(0) }
        fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
            if let Some(i) = self.find(path) {
                let d = &mut self.files[i].2;
                if d.len() < off + data.len() { d.resize(off + data.len(), 0); }
                d[off..off + data.len()].copy_from_slice(data);
                return Ok(data.len());
            }
            // New file: ensure the parent directory exists ("/" is implicit).
            let parent = parent(path);
            if parent.len() > 1 && self.find(parent).is_none() { return Err(crate::errno::ENOENT); }
            let mut v = alloc::vec![0u8; off + data.len()];
            v[off..off + data.len()].copy_from_slice(data);
            self.files.push((path.to_vec(), KIND_FILE, v));
            Ok(data.len())
        }
        fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
            let i = self.find(path).ok_or(crate::errno::ENOENT)?;
            self.files[i].2.resize(len, 0);
            Ok(())
        }
        fn mkdir(&mut self, path: &[u8]) -> Result<(), u32> {
            if self.find(path).is_some() { return Err(crate::errno::EEXIST); }
            self.files.push((path.to_vec(), KIND_DIR, alloc::vec::Vec::new()));
            Ok(())
        }
        fn unlink(&mut self, path: &[u8]) -> Result<(), u32> {
            match self.find(path) { Some(i) => { self.files.remove(i); Ok(()) }, None => Err(crate::errno::ENOENT) }
        }
    }

    #[test]
    fn sync_then_restore_roundtrip() {
        let mut disk = MemFs::new();
        disk.mkdir(b"/var").unwrap();
        disk.mkdir(b"/var/lib").unwrap();
        disk.mkdir(b"/var/lib/easyos").unwrap();
        // A lower fs + overlay (simple in-memory lower with one file).
        let mut lower = MemFs::new();
        lower.write_at(b"/lower.txt", 0, b"base").unwrap();
        // Overlay writes a file and a directory.
        let mut ov = MemFs::new();
        ov.write_at(b"/hello", 0, b"world").unwrap();
        ov.mkdir(b"/dir").unwrap();
        let mut scratch = alloc::vec![0u8; 1 << 16];
        let n = persist::sync(&mut ov, &mut disk, persist::UPPER_PATH, 12345, &mut scratch).unwrap();
        assert!(n > 14);
        // Restore into a fresh overlay.
        let mut ov2 = MemFs::new();
        let applied = persist::restore(&mut ov2, &mut disk, persist::UPPER_PATH, &mut scratch).unwrap();
        assert_eq!(applied, 2);
        assert_eq!(ov2.stat(b"/hello").unwrap(), (KIND_FILE, 5));
        let mut b = [0u8; 5];
        ov2.read_at(b"/hello", 0, &mut b).unwrap();
        assert_eq!(&b, b"world");
        assert_eq!(ov2.stat(b"/dir").unwrap().0, KIND_DIR);
    }
}

/// Persistence of a writable overlay to a persistent filesystem backend
/// (e.g. `vfsd`'s overlay -> `minixfsd`), so writes survive a reboot
/// (POSIX gap 10.2: the overlay used to live only in memory).
///
/// The overlay is serialized as `CUBELAYER1` (`dump_overlay`), which a
/// persistent backend writes to a file (e.g. `/var/lib/easyos/upper.img`).
/// On boot the same file is read back and replayed into the overlay.
pub mod persist {
    use super::*;
    use crate::errno;

    /// Default file holding the serialized overlay on the persistent fs.
    pub const UPPER_PATH: &[u8] = b"/var/lib/easyos/upper.img";

    /// Write the overlay's `CUBELAYER1` dump to `path` on `fs`, then stamp
    /// its mtime with `now_ns` (if the backend supports mtime).
    pub fn sync<L: Lower>(overlay: &mut L, fs: &mut dyn Lower, path: &[u8], now_ns: u64, scratch: &mut [u8]) -> Result<usize, u32> {
        let buf = scratch;
        let n = match overlay.dump_overlay(buf) {
            Some(n) if n > 0 => n,
            Some(_) => return Err(errno::ENOSPC),
            None => return Err(errno::ENOSYS),
        };
        fs.write_at(path, 0, &buf[..n])?;
        fs.truncate(path, n)?;
        let _ = fs.set_mtime(path, now_ns);
        Ok(n)
    }

    /// Replay a `CUBELAYER1` dump (read from `path` on `fs`) into `overlay`:
    /// every directory/file/symlink is recreated (whiteouts unlink the lower
    /// path). Returns the number of entries applied.
    pub fn restore<L: Lower>(overlay: &mut L, fs: &mut dyn Lower, path: &[u8], scratch: &mut [u8]) -> Result<usize, u32> {
        let buf = scratch;
        let n = fs.read_at(path, 0, buf)?;
        if n < 14 || &buf[0..10] != b"CUBELAYER1" { return Err(errno::EINVAL); }
        let count = u32::from_le_bytes(buf[10..14].try_into().unwrap()) as usize;
        let mut o = 14usize;
        let mut applied = 0usize;
        for _ in 0..count {
            if o + 2 > n { break; }
            let pl = u16::from_le_bytes(buf[o..o + 2].try_into().unwrap()) as usize; o += 2;
            if o + pl + 9 > n { break; }
            let pathb = &buf[o..o + pl]; o += pl;
            let kind = buf[o]; o += 1;
            let _mode = u32::from_le_bytes(buf[o..o + 4].try_into().unwrap()); o += 4;
            let dl = u32::from_le_bytes(buf[o..o + 4].try_into().unwrap()) as usize; o += 4;
            if o + dl > n { break; }
            let data = &buf[o..o + dl]; o += dl;
            match kind {
                KIND_DIR => { let _ = overlay.mkdir(pathb); }
                KIND_WHITEOUT => { let _ = overlay.unlink(pathb); }
                KIND_SYMLINK => { let _ = overlay.symlink(pathb, data); }
                _ => {
                    // Ensure the parent directories exist in the overlay.
                    let parent = super::parent(pathb);
                    if parent.len() > 1 { let _ = overlay.mkdir(parent); }
                    if overlay.write_at(pathb, 0, data).is_ok() {
                        let _ = overlay.truncate(pathb, data.len());
                    }
                }
            }
            applied += 1;
        }
        Ok(applied)
    }
}

/// Copy a NUL-terminated path out of a session frame buffer.
pub fn cstr(buf: &[u8]) -> &[u8] {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..n]
}


// ---------------------------------------------------------------------------
// Client side
// ---------------------------------------------------------------------------

/// Client VA where an [`FsClient`] maps its reusable data Frame. Distinct
/// from the server-side `ipc::RECV_FRAME_VA` and from the other fixed service
/// VAs (vfsd/displayd/netstack scratch frames). Each client process has its own
/// VSpace, so the same VA is safe in every client.
#[cfg(target_arch = "riscv64")]
pub const FS_CLIENT_VA: u64 = 0x2E_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const FS_CLIENT_VA: u64 = 0x7000_9000_0000;

/// One reusable data Frame for all FsSession RPCs: created once via
/// `Untyped_Retype` (`caps::create_frame`), mapped into the client's VSpace at
/// [`FS_CLIENT_VA`], and transferred by capability on every call (the server
/// maps the same physical pages into its own VSpace and unmaps after the
/// request). Reusing the frame avoids a retype/map/unmap cycle per call.
pub struct FsClient {
    ep: u64,
    frame_cap: u64,
    va: *mut u8,
    frame_len: usize,
}

impl FsClient {
    /// Open a client session on `ep` using a fresh 4 KiB Frame. Returns `None`
    /// when the Frame cannot be retyped or mapped.
    pub unsafe fn open(ep: u64) -> Option<FsClient> {
        let cap = crate::caps::create_frame().ok()?;
        Self::with_frame(ep, cap, FS_CLIENT_VA, 4096)
    }

    /// Open a client session on `ep` using a fresh 2 MiB large Frame so one
    /// `OP_READ_AT`/`OP_WRITE` can carry up to ~2 MiB instead of 3840 bytes
    /// (issue #8: avoids looping 17 times per 64 KiB chunk).
    pub unsafe fn open_large(ep: u64) -> Option<FsClient> {
        let cap = crate::caps::create_large_frame().ok()?;
        Self::with_frame(ep, cap, FS_CLIENT_VA, 2 << 20)
    }

    /// Open a client session with a caller-owned Frame capability mapped at
    /// `va` with at least `frame_len` bytes (the frame must stay mapped and
    /// owned by the caller for the lifetime of the client).
    pub unsafe fn with_frame(ep: u64, frame_cap: u64, va: u64, frame_len: usize) -> Option<FsClient> {
        if frame_len < SESS_HDR { return None; }
        if crate::caps::frame_map(frame_cap, easyrt::SELF_VSPACE, va, easyrt::CAP_READ_WRITE, 0).is_err() {
            return None;
        }
        Some(FsClient { ep, frame_cap, va: va as *mut u8, frame_len })
    }

    #[inline]
    fn frame(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.va, self.frame_len) }
    }

    #[inline]
    fn max_data(&self) -> usize { self.frame_len.saturating_sub(SESS_HDR) }

    fn put_path(&mut self, path: &[u8]) -> Result<(), u32> {
        if path.len() + 1 > SESS_HDR { return Err(crate::errno::ENAMETOOLONG); }
        let f = self.frame();
        for b in &mut f[..SESS_HDR] { *b = 0; }
        f[..path.len()].copy_from_slice(path);
        Ok(())
    }

    /// Issue one request; `stage` is the number of data bytes the caller
    /// prepared after `SESS_HDR` (sent as MR2 = SESS_HDR + stage so the server
    /// sizes its data slice exactly).
    fn call(&mut self, op: u32, arg: u64, off: u64, stage: usize) -> Result<u64, u32> {
        let words = [arg, off, (SESS_HDR + stage) as u64, 0];
        let caps = [self.frame_cap];
        let m = unsafe { crate::ipc::call(self.ep, op as u64, &words, &caps) };
        let r = crate::session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Bind this client's session root (`OP_SET_ROOT`). The server keys roots
    /// by the request badge, so a badged endpoint gives per-zone isolation.
    pub fn set_root(&mut self, path: &[u8]) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_SET_ROOT, 0, 0, 0).map(|_| ())
    }

    pub fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        self.put_path(path)?;
        let w = self.call(OP_STAT, 0, 0, 0)?;
        Ok(decode_stat(w))
    }

    pub fn size(&mut self, path: &[u8]) -> Result<u64, u32> {
        self.put_path(path)?;
        self.call(OP_SIZE, 0, 0, 0)
    }

    /// Read up to `out.len()` bytes starting at `off`, looping over the data
    /// frame capacity when the caller's buffer is larger than one frame.
    pub fn read_at(&mut self, path: &[u8], off: u64, out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        if max == 0 { return Err(crate::errno::EINVAL); }
        let mut done = 0usize;
        while done < out.len() {
            let want = core::cmp::min(out.len() - done, max);
            self.put_path(path)?;
            let n = self.call(OP_READ_AT, want as u64, off + done as u64, want)? as usize;
            let n = core::cmp::min(n, want);
            if n == 0 { break; }
            out[done..done + n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
            done += n;
            if n < want { break; }
        }
        Ok(done)
    }

    pub fn read(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(out.len(), max);
        if max == 0 { return Err(crate::errno::EINVAL); }
        self.put_path(path)?;
        let n = self.call(OP_READ, want as u64, 0, want)? as usize;
        let n = core::cmp::min(n, want);
        out[..n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
        Ok(n)
    }

    /// Dump the server's writable overlay as `CUBELAYER1` into `out`
    /// (`OP_DUMP_OVERLAY`, issue #16). Returns the number of bytes written.
    pub fn dump_overlay(&mut self, out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(out.len(), max);
        if max == 0 || want == 0 { return Err(crate::errno::EINVAL); }
        // Path header is unused for the dump; zero it.
        for b in &mut self.frame()[..SESS_HDR] { *b = 0; }
        // `stage` = want so MR2 = SESS_HDR + want (the server sizes its data
        // slice from MR2; 0 would make data_len == 0).
        let n = self.call(OP_DUMP_OVERLAY, want as u64, 0, want)? as usize;
        let n = core::cmp::min(n, want);
        out[..n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
        Ok(n)
    }

    /// File-backed mmap: read the page containing `file_off` into `out`
    /// (up to one 4 KiB page, zero-padded) via `OP_PAGE_GET`.
    pub fn page_get(&mut self, path: &[u8], file_off: u64, out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(out.len(), max).min(crate::filemap::PAGE_SIZE);
        if want == 0 { return Err(crate::errno::EINVAL); }
        self.put_path(path)?;
        let off = file_off & !((crate::filemap::PAGE_SIZE as u64) - 1);
        for b in self.frame()[SESS_HDR..SESS_HDR + want].iter_mut() { *b = 0; }
        let n = self.call(OP_PAGE_GET, want as u64, off, want)? as usize;
        let n = core::cmp::min(n, want);
        out[..n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
        Ok(n)
    }

    /// File-backed mmap write-back: write `data` at `file_off` via
    /// `OP_PAGE_PUT` (page-aligned offset).
    pub fn page_put(&mut self, path: &[u8], file_off: u64, data: &[u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(data.len(), max);
        if want == 0 { return Err(crate::errno::EINVAL); }
        self.put_path(path)?;
        self.frame()[SESS_HDR..SESS_HDR + want].copy_from_slice(&data[..want]);
        let off = file_off & !((crate::filemap::PAGE_SIZE as u64) - 1);
        self.call(OP_PAGE_PUT, want as u64, off, want).map(|v| v as usize)
    }

    /// Persist the server's writable overlay to `path` on its persistent
    /// backend (`OP_SYNC_OVERLAY`). The frame carries `[path NUL][scratch]`;
    /// returns the CUBELAYER1 length written.
    pub fn sync_overlay(&mut self, path: &[u8]) -> Result<usize, u32> {
        self.put_path(path)?;
        // The data area is the scratch for the CUBELAYER1 dump; `arg` = scratch
        // length.
        let n = self.call(OP_SYNC_OVERLAY, self.max_data() as u64, 0, self.max_data())? as usize;
        Ok(n)
    }

    /// Restore a persisted overlay from `path` (`OP_RESTORE_OVERLAY`);
    /// returns the number of entries replayed.
    pub fn restore_overlay(&mut self, path: &[u8]) -> Result<usize, u32> {
        self.put_path(path)?;
        let n = self.call(OP_RESTORE_OVERLAY, self.max_data() as u64, 0, self.max_data())? as usize;
        Ok(n)
    }

    /// Create a symlink `path -> target` in the server's writable overlay
    /// (`OP_SYMLINK`, issue #22). Fails with EEXIST if `path` already exists.
    pub fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<(), u32> {
        let max = self.max_data();
        if target.len() > max { return Err(crate::errno::ENOSPC); }
        self.put_path(path)?;
        self.frame()[SESS_HDR..SESS_HDR + target.len()].copy_from_slice(target);
        self.call(OP_SYMLINK, target.len() as u64, 0, target.len()).map(|_| ())
    }

    pub fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(out.len(), max);
        if max == 0 { return Err(crate::errno::EINVAL); }
        self.put_path(path)?;
        let n = self.call(OP_READDIR, want as u64, 0, want)? as usize;
        let n = core::cmp::min(n, want);
        out[..n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
        Ok(n)
    }

    pub fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let max = self.max_data();
        let want = core::cmp::min(out.len(), max);
        if max == 0 { return Err(crate::errno::EINVAL); }
        self.put_path(path)?;
        let n = self.call(OP_READLINK, want as u64, 0, want)? as usize;
        let n = core::cmp::min(n, want);
        out[..n].copy_from_slice(&self.frame()[SESS_HDR..SESS_HDR + n]);
        Ok(n)
    }

    /// Write `data` at `off`, looping over the data-frame capacity.
    pub fn write_at(&mut self, path: &[u8], off: u64, data: &[u8]) -> Result<usize, u32> {
        let max = self.max_data();
        if max == 0 { return Err(crate::errno::EINVAL); }
        let mut done = 0usize;
        while done < data.len() {
            let n = core::cmp::min(data.len() - done, max);
            self.put_path(path)?;
            {
                let f = self.frame();
                f[SESS_HDR..SESS_HDR + n].copy_from_slice(&data[done..done + n]);
            }
            let w = self.call(OP_WRITE, n as u64, off + done as u64, n)? as usize;
            let w = core::cmp::min(w, n);
            done += w;
            if w < n { break; }
        }
        Ok(done)
    }

    pub fn truncate(&mut self, path: &[u8], len: u64) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_TRUNCATE, len, 0, 0).map(|_| ())
    }

    pub fn mkdir(&mut self, path: &[u8]) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_MKDIR, 0, 0, 0).map(|_| ())
    }

    pub fn unlink(&mut self, path: &[u8]) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_UNLINK, 0, 0, 0).map(|_| ())
    }

    /// Change the permission bits of `path` to `mode` (P3.13).
    pub fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_CHMOD, mode as u64, 0, 0).map(|_| ())
    }

    /// statfs field (P2-5, see `OP_STATFS`): `field` selects total/used/free
    /// data bytes, entries, or path bytes. Returns ENOSYS when the server
    /// backend has no overlay statistics.
    pub fn statfs_field(&mut self, field: u8) -> Result<u64, u32> {
        self.put_path(b"/")?;
        self.call(OP_STATFS, 0, field as u64, 0)
    }

    /// Advisory lock on `path` (P0-2): `op` 1 = shared, 2 = exclusive,
    /// 3 = unlock. `owner` is the caller's badge; conflicts return EAGAIN.
    pub fn flock(&mut self, path: &[u8], owner: u64, op: u8) -> Result<(), u32> {
        self.put_path(path)?;
        self.call(OP_FLOCK, owner, op as u64, 0).map(|_| ())
    }

    /// Overlay quota (P0-2): `field` 0 = max data bytes, 1 = max entries;
    /// `limit` 0 = query. Returns the effective limit (0 = unlimited).
    pub fn quota(&mut self, field: u8, limit: u64) -> Result<u64, u32> {
        self.put_path(b"/")?;
        self.call(OP_QUOTA, field as u64, limit, 0)
    }

    /// Rename `from` to `to`; the destination path travels as a NUL-terminated
    /// string in the data area after `SESS_HDR`.
    pub fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), u32> {
        if to.len() + 1 > self.max_data() { return Err(crate::errno::ENAMETOOLONG); }
        self.put_path(from)?;
        {
            let f = self.frame();
            for b in &mut f[SESS_HDR..SESS_HDR + to.len() + 1] { *b = 0; }
            f[SESS_HDR..SESS_HDR + to.len()].copy_from_slice(to);
        }
        self.call(OP_RENAME, 0, 0, to.len() + 1).map(|_| ())
    }

    pub fn close_session(&mut self) -> Result<(), u32> {
        self.call(OP_CLOSE_SESSION, 0, 0, 0).map(|_| ())
    }
}
