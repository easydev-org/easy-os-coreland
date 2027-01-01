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

/// A client data Frame mapping kept mapped across requests (issue #13):
/// mapping a 2 MiB Frame per request (PD leaf replace + AlignmentError retry
/// + unmap) made metadata-heavy clients several times slower. Each distinct
/// client Frame is mapped once at a private 2 MiB-aligned window; the server
/// keeps a private copy of the caller's Frame cap and unmaps/deletes it when
/// the session closes, the cache is full, or the frame changes.
///
/// Windows are handed out monotonically from a region above every server VA
/// and never reused: seL4 `Page_Unmap` removes the leaf but leaves the
/// intermediate PageTable cap in the PD, so mapping a 2 MiB Frame over a
/// previously 4 KiB-mapped PD slot would fail with AlignmentError forever.
#[derive(Clone, Copy)]
struct FrameMap {
    used: bool,
    badge: u64,
    /// Session-private copy of the client's Frame cap (CSpace slot).
    cap: u64,
    va: *mut u8,
    #[allow(dead_code)]
    win: u64,
    /// Identity of the client's frame cap: Page_GetAddress (physical base).
    pa: u64,
    /// Declared buffer length used for the last request.
    len: usize,
    /// Recency stamp for eviction when all slots are in use.
    last_use: u64,
}
const EMPTY_FMAP: FrameMap = FrameMap {
    used: false, badge: 0, cap: 0, va: core::ptr::null_mut(), win: 0,
    pa: 0, len: 0, last_use: 0,
};
/// Base of the FsSession private mapping window region. Well above all
/// service VAs (IMAGE_VA/BLOB_WIN_VA/ARENA_VA etc. live in 0x7000_0000_0000
/// and 0x2000_0000_0000 ranges).
#[cfg(target_arch = "riscv64")]
const FRAME_WIN_BASE: u64 = 0x30_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const FRAME_WIN_BASE: u64 = 0x7010_0000_0000;
const FRAME_WIN_STRIDE: u64 = 2 << 20;

pub struct FsSession {
    roots: [Root; MAX_SESSIONS],
    frames: [FrameMap; MAX_SESSIONS],
    clock: u64,
    next_win: u64,
}

impl FsSession {
    pub const fn new() -> FsSession {
        FsSession {
            roots: [EMPTY_ROOT; MAX_SESSIONS],
            frames: [EMPTY_FMAP; MAX_SESSIONS],
            clock: 0,
            next_win: FRAME_WIN_BASE,
        }
    }

    unsafe fn release_frame(&mut self, i: usize) {
        let f = self.frames[i];
        if f.used {
            let _ = easyrt::frame_unmap(f.cap);
            let _ = easyrt::cnode_delete(f.cap, easyrt::ROOT_DEPTH as u64);
        }
        self.frames[i] = EMPTY_FMAP;
    }

    /// Drop the cached frame mappings of session `badge` (unmap + delete copy).
    unsafe fn drop_frame(&mut self, badge: u64) {
        for i in 0..self.frames.len() {
            if self.frames[i].used && self.frames[i].badge == badge {
                self.release_frame(i);
            }
        }
    }

    /// Return the persistent mapping for `req`'s frame cap, reusing an
    /// existing mapping of the same physical frame or creating one at a fresh
    /// 2 MiB-aligned window. The caller's receive-slot cap is released by
    /// `session::serve`; the session keeps its own CSpace copy.
    unsafe fn frame_for(&mut self, req: &Request, frame_len: usize) -> Option<*mut u8> {
        let cap = req.cap(0);
        if cap == 0 { return None; }
        let pa = easyrt::frame_get_address(cap).ok()?;
        self.clock = self.clock.wrapping_add(1);
        let now = self.clock;
        // 1) Same physical frame already cached under the same request shape?
        // Validate that the cached mapping cap is still alive: if the client
        // was restarted, its arena was revoked and the server's duplicated
        // Frame cap (and its page-table mapping) were wiped even though the
        // restarted client may reuse the same physical page. Reusing the stale
        // cached VA then faults on access. Drop dead entries and remap.
        if let Some(i) = self.frames.iter().position(|f| f.used && f.pa == pa) {
            if easyrt::debug_cap_identify(self.frames[i].cap) == 1 {
                self.frames[i].last_use = now;
                self.frames[i].len = frame_len;
                self.frames[i].badge = req.badge;
                return Some(self.frames[i].va);
            }
            self.frames[i] = EMPTY_FMAP;
        }
        // 2) Free slot, or evict the least-recently-used mapping.
        let i = if let Some(i) = self.frames.iter().position(|f| !f.used) {
            i
        } else {
            let mut victim = 0usize;
            let mut oldest = u64::MAX;
            for (k, f) in self.frames.iter().enumerate() {
                if f.last_use < oldest { oldest = f.last_use; victim = k; }
            }
            self.release_frame(victim);
            victim
        };
        // Allocate a session-private copy of the caller's Frame cap.
        let copy = crate::caps::alloc_slot();
        if easyrt::cnode_copy(copy, easyrt::ROOT_DEPTH as u64, easyrt::SELF_CNODE, cap,
                              easyrt::ROOT_DEPTH as u64, easyrt::CAP_READ | easyrt::CAP_WRITE,
                              easyrt::SELF_CNODE).is_err() {
            return None;
        }
        let win = self.next_win;
        self.next_win = self.next_win.wrapping_add(FRAME_WIN_STRIDE);
        let rights = crate::ipc::CAP_RW();
        // `caps::frame_map` creates the explicit PageTable path on demand
        // (seL4 Page_Map no longer allocates intermediate tables implicitly).
        if crate::caps::frame_map(copy, easyrt::SELF_VSPACE, win, rights, 0).is_err() {
            let _ = easyrt::cnode_delete(copy, easyrt::ROOT_DEPTH as u64);
            return None;
        }
        let va = win as *mut u8;
        self.frames[i] = FrameMap {
            used: true, badge: req.badge, cap: copy, va, win, pa, len: frame_len, last_use: now,
        };
        Some(va)
    }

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
        // A Frame-less request (OP_CLOSE_SESSION and metadata ops with no
        // attached frame) still has to reach `handle` (path lives in the
        // frame for every FsSession request, so callers always attach one).
        let va = match self.frame_for(req, frame_len) {
            Some(p) => p,
            None => {
                if req.cap(0) == 0 {
                    // No frame: still allow OP_CLOSE_SESSION (drops the cached
                    // mapping) and report EINVAL for data ops.
                    if req.op == fs::OP_CLOSE_SESSION {
                        self.drop_frame(req.badge);
                        return Reply::ok(0);
                    }
                    return Reply::err(errno::EINVAL);
                }
                return Reply::err(errno::EINVAL);
            }
        };
        let r = self.handle(b, req, va, frame_len);
        if req.op == fs::OP_CLOSE_SESSION {
            self.drop_frame(req.badge);
        }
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
            fs::OP_CHMOD => b.chmod(canon, arg as u16).map(|_| 0),
            fs::OP_STATFS => match b.statfs(req.word(1) as u8) {
                Some(v) => Ok(v),
                None => Err(errno::ENOSYS),
            },
            fs::OP_FLOCK => b.flock(canon, req.word(0), req.word(1) as u8),
            fs::OP_QUOTA => Ok(b.quota(req.word(0) as u8, req.word(1))),
            fs::OP_UNLINK => b.unlink(canon).map(|_| 0),
            fs::OP_RENAME => {
                // Destination path is stored in the data area as a C string.
                let dst = fs::cstr(data);
                match join_path(self.root_for(req.badge), dst) {
                    Some((dp, dn)) => b.rename(canon, &dp[..dn]).map(|_| 0),
                    None => Err(errno::ENAMETOOLONG),
                }
            }
            fs::OP_SYMLINK => {
                // Target is in the data area; length is MR0 (arg).
                let n = arg.min(data_len);
                b.symlink(canon, &data[..n]).map(|_| 0)
            }
            fs::OP_SYNC_OVERLAY => {
                // Path is the FsSession header (`canon`); the data area is the
                // scratch buffer for the CUBELAYER1 dump.
                b.sync_overlay(canon, 0, data).map(|v| v as u64)
            }
            fs::OP_PAGE_GET => {
                // File-backed mmap: fill the caller's page Frame (the data
                // area, frame_len - SESS_HDR bytes) with one page of `canon`
                // at off = req.word(1), zeroing the tail. Also reports the
                // page's valid length in MR1 so the client knows EOF.
                let off = req.word(1) as usize;
                let n = data_len.min(crate::filemap::PAGE_SIZE);
                for x in data[..n].iter_mut() { *x = 0; }
                match b.stat(canon) {
                    Ok((k, _)) if k == fs::KIND_DIR => Err(errno::EISDIR),
                    _ => b.read_at(canon, off, &mut data[..n]).map(|got| got as u64),
                }
            }
            fs::OP_PAGE_PUT => {
                // File-backed mmap write-back: the caller's page Frame holds
                // the dirty page; write it to `canon` at off = req.word(1).
                let off = req.word(1) as usize;
                let n = arg.min(data_len);
                b.write_at(canon, off, &data[..n]).map(|w| w as u64)
            }
            fs::OP_RESTORE_OVERLAY => {
                // Path is the FsSession header (`canon`); the data area is the
                // scratch buffer to read the CUBELAYER1 dump into.
                b.restore_overlay(canon, data).map(|v| v as u64)
            }
            fs::OP_DUMP_OVERLAY => {
                // The path header is ignored; the whole data area is the
                // CUBELAYER1 output buffer. `arg` is the caller's buffer size.
                let cap = arg.min(data_len);
                match b.dump_overlay(&mut data[..cap]) {
                    Some(n) if n > 0 => Ok(n as u64),
                    Some(_) => Err(errno::ENOSPC),
                    None => Err(errno::ENOSYS),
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
