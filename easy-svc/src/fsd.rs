//! Shared FsSession request dispatcher.
//!
//! One implementation of the `easy-svc::fs` wire protocol shared by every fs
//! server (`fs-image`, `fs-minix`, `fs-sqfs`): the backend only implements
//! [`Lower`]; this module handles per-session roots (`OP_SET_ROOT`), path
//! canonicalisation into the session root, request decoding and reply
//! encoding.
//!
//! Request layout on the wire (see `easy_svc::fs`):
//!   label   = opcode
//!   MR0     = arg: byte length for READ/READ_AT/READDIR/READLINK/WRITE/
//!             TRUNCATE (0 for STAT/SIZE/SET_ROOT)
//!   MR1     = byte offset into the file (READ_AT and WRITE)
//!   MR2     = total data-frame length (`SESS_HDR + data capacity`)
//!   extra cap 0 = a data frame mapped into the server; its mapped VA is
//!                 passed to [`FsSession::handle`] together with its length.
//!   frame[0..SESS_HDR] : NUL-terminated path (relative to the session root)
//!   frame[SESS_HDR..]  : caller data buffer (for RENAME: NUL-terminated dst)
//! STAT replies use [`fs::stat_word`]; errors use the low 32 bits.

use crate::errno;
use crate::fs::{self, join_path, Lower, PATH_MAX};
use crate::session::{Reply, Request};

/// Per-client session state: an optional root directory (canonical absolute
/// path inside the backend, default "/") keyed by the request badge.
pub const MAX_SESSIONS: usize = 16;

#[derive(Clone, Copy)]
pub struct Root {
    used: bool,
    badge: u64,
    path: [u8; PATH_MAX],
    len: usize,
}
const EMPTY_ROOT: Root = Root { used: false, badge: 0, path: [0; PATH_MAX], len: 0 };

pub struct FsSession {
    roots: [Root; MAX_SESSIONS],
}

impl FsSession {
    pub const fn new() -> FsSession { FsSession { roots: [EMPTY_ROOT; MAX_SESSIONS] } }

    fn root_for(&self, badge: u64) -> &[u8] {
        for r in &self.roots {
            if r.used && r.badge == badge { return &r.path[..r.len]; }
        }
        b"/"
    }

    fn set_root(&mut self, badge: u64, path: &[u8]) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let slot = self.roots.iter().position(|r| r.used && r.badge == badge)
            .or_else(|| self.roots.iter().position(|r| !r.used))
            .ok_or(errno::ENOSPC)?;
        self.roots[slot] = Root { used: true, badge, path: p, len: n };
        Ok(())
    }

    /// Handle one FsSession request whose data Frame was delivered as a
    /// capability (seL4 extra cap): the kernel installed it into `req.cap(0)`
    /// (the server receive slot). Map it at `crate::ipc::RECV_FRAME_VA`, run
    /// the request, then unmap. `frame_len` is the declared buffer length.
    pub unsafe fn handle_frame<L: Lower>(
        &mut self, b: &mut L, req: &Request, frame_len: usize,
    ) -> Reply {
        let cap = req.cap(0);
        let va = match crate::ipc::map_recv_frame(cap, crate::ipc::RECV_FRAME_VA, crate::ipc::CAP_RW()) {
            Some(p) => p,
            None => return Reply::err(errno::EINVAL),
        };
        let r = self.handle(b, req, va, frame_len);
        let _ = easyrt::frame_unmap(cap);
        r
    }

    /// Handle one FsSession request against backend `b`. `frame_va` points to
    /// a mapped buffer of `frame_len` bytes holding the path at offset 0 and
    /// the caller data area at `SESS_HDR` (zero when no frame was attached).
    pub unsafe fn handle<L: Lower>(
        &mut self, b: &mut L, req: &Request, frame_va: *mut u8, frame_len: usize,
    ) -> Reply {
        let (op, arg) = (req.op, req.arg as usize);
        if op == fs::OP_CLOSE_SESSION { return Reply::ok(0); }
        let frame = if frame_va.is_null() || frame_len < fs::SESS_HDR {
            &mut [][..]
        } else {
            core::slice::from_raw_parts_mut(frame_va, frame_len)
        };
        if frame.len() < fs::SESS_HDR {
            return Reply::err(errno::EINVAL);
        }
        let path = fs::cstr(&frame[..fs::SESS_HDR]);
        if op == fs::OP_SET_ROOT {
            // Verify the target is a directory in the backend.
            let (cp, cn) = match join_path(self.root_for(req.badge), path) {
                Some(v) => v,
                None => return Reply::err(errno::ENAMETOOLONG),
            };
            return match b.stat(&cp[..cn]) {
                Ok((k, _)) if k == fs::KIND_DIR => match self.set_root(req.badge, &cp[..cn]) {
                    Ok(()) => Reply::ok(1),
                    Err(e) => Reply::err(e),
                },
                Ok(_) => Reply::err(errno::ENOTDIR),
                Err(e) => Reply::err(e),
            };
        }
        let (cp, cn) = match join_path(self.root_for(req.badge), path) {
            Some(v) => v,
            None => return Reply::err(errno::ENAMETOOLONG),
        };
        let canon = &cp[..cn];
        let data = &mut frame[fs::SESS_HDR..];
        let data_len = data.len();
        let r: Result<u64, u32> = match op {
            fs::OP_SIZE => match b.stat(canon) {
                Ok((k, sz)) => if k == fs::KIND_DIR { Err(errno::EISDIR) } else { Ok(sz) },
                Err(e) => Err(e),
            },
            fs::OP_STAT => match b.stat(canon) {
                Ok((k, sz)) => Ok(fs::stat_word(k, sz)),
                Err(e) => Err(e),
            },
            fs::OP_READ => match b.stat(canon) {
                Ok((k, _)) if k == fs::KIND_DIR => Err(errno::EISDIR),
                _ => b.read_at(canon, 0, &mut data[..arg.min(data_len)]).map(|n| n as u64),
            },
            fs::OP_READ_AT => {
                let off = req.word(1) as usize;
                let cap = arg.min(data.len());
                match b.stat(canon) {
                    Ok((k, _)) if k == fs::KIND_DIR => Err(errno::EISDIR),
                    _ => b.read_at(canon, off, &mut data[..cap]).map(|n| n as u64),
                }
            }
            fs::OP_READDIR => b.readdir(canon, &mut data[..arg.min(data_len)]).map(|n| n as u64),
            fs::OP_READLINK => b.readlink(canon, &mut data[..arg.min(data_len)]).map(|n| n as u64),
            fs::OP_WRITE => {
                let off = req.word(1) as usize;
                let n = arg.min(data.len());
                b.write_at(canon, off, &data[..n]).map(|n| n as u64)
            }
            fs::OP_TRUNCATE => b.truncate(canon, arg).map(|_| 0),
            fs::OP_MKDIR => b.mkdir(canon).map(|_| 0),
            fs::OP_UNLINK => b.unlink(canon).map(|_| 0),
            fs::OP_RENAME => {
                // Destination path is stored in the data area as a C string.
                let dst = fs::cstr(data);
                match join_path(self.root_for(req.badge), dst) {
                    Some((dp, dn)) => b.rename(canon, &dp[..dn]).map(|_| 0),
                    None => Err(errno::ENAMETOOLONG),
                }
            }
            _ => Err(errno::ENOSYS),
        };
        match r {
            Ok(v) => Reply::ok(v),
            Err(e) => Reply::err(e),
        }
    }
}
