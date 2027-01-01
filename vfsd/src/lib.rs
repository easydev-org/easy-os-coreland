//! vfsd — the shared VFS daemon: a writable overlay (`Lower`) over a lower
//! filesystem (`fs-image` / `fs-sqfs` / `fs-minix`).
//!
//! Semantics (copy-on-write, flat byte arena):
//!   * reads check the overlay first; if the path is absent there (or hidden by
//!     a whiteout) the lower backend is consulted;
//!   * the first write to a lower file copies its content into the overlay,
//!     later writes patch the overlay copy;
//!   * unlink of a lower path records a whiteout (`KIND_WHITEOUT`) so the lower
//!     entry is hidden; mkdir/create/rename live in the overlay;
//!   * readdir merges overlay entries with lower entries not shadowed.
//!
//! The whole implementation is `#![no_std]` and generic over the lower
//! backend: host tests exercise the exact same code as the ring-3 server.

#![no_std]
#![allow(unsafe_code)]

pub mod service;

#[cfg(test)]
extern crate std;

use easy_svc::errno;
use easy_svc::fs::{self, Lower, KIND_DIR, KIND_FILE, KIND_SYMLINK, KIND_WHITEOUT, PATH_MAX};

/// Maximum overlay entries (issue #16: a real Arch XFCE desktop session needs
/// >200 overlay entries plus whiteouts; 128 was too small).
pub const MAX_ENTRIES: usize = 1024;

#[derive(Clone, Copy)]
struct OvEnt {
    used: bool,
    kind: u8,
    /// Permission bits + type (P2-5): 0o644 files, 0o755 dirs, 0o777
    /// symlinks by default; changed by OP_CHMOD and persisted in CUBELAYER1.
    mode: u16,
    name_off: u32,
    name_len: u32,
    data_off: usize,
    data_len: usize,
}
/// A free range (offset, length) in the path or data arena; coalesced on
/// insert when adjacent.
#[derive(Clone, Copy)]
struct FreeRange { off: u32, len: u32 }
/// One advisory lock entry (P0-2): canonical path + owner badge + kind
/// (0 = free, 1 = shared, 2 = exclusive).
#[derive(Clone, Copy)]
struct FileLock { used: bool, kind: u8, owner: u64, path_off: u32, path_len: u32 }
const EMPTY_LOCK: FileLock = FileLock { used: false, kind: 0, owner: 0, path_off: 0, path_len: 0 };
const EMPTY_ENT: OvEnt = OvEnt { used: false, kind: 0, mode: 0, name_off: 0, name_len: 0, data_off: 0, data_len: 0 };
/// Default permission bits for a new overlay entry of `kind`.
const fn default_mode(kind: u8) -> u16 {
    match kind { KIND_DIR => 0o755, KIND_SYMLINK => 0o777, KIND_WHITEOUT => 0, _ => 0o644 }
}

/// Overlay root + writable byte arena. All entries are addressed by canonical
/// absolute paths ("/etc/hosts").
pub struct Overlay<L: Lower> {
    lower: L,
    entries: [OvEnt; MAX_ENTRIES],
    arena: &'static mut [u8],
    arena_used: usize,
    paths: &'static mut [u8],
    path_used: usize,
    free_paths: [FreeRange; 128],
    nfree: usize,
    free_arena: [FreeRange; 128],
    nfree_arena: usize,
    /// Advisory locks (P0-2): per-path (kind 1=shared, 2=exclusive) + owner
    /// badge. `kind 0` = free slot.
    locks: [FileLock; 32],
    /// Overlay quota limits (P0-2): 0 = unlimited. `quota_bytes` caps
    /// `arena_used`, `quota_entries` caps used overlay entries.
    quota_bytes: u64,
    quota_entries: u64,
}

impl<L: Lower> Overlay<L> {
    pub fn new(lower: L, arena: &'static mut [u8], paths: &'static mut [u8]) -> Overlay<L> {
        Overlay { lower, entries: [EMPTY_ENT; MAX_ENTRIES], arena, arena_used: 0, paths, path_used: 0,
                   free_paths: [FreeRange { off: 0, len: 0 }; 128], nfree: 0,
                   free_arena: [FreeRange { off: 0, len: 0 }; 128], nfree_arena: 0,
                   locks: [EMPTY_LOCK; 32], quota_bytes: 0, quota_entries: 0 }
    }

    fn name_of(&self, e: &OvEnt) -> &[u8] {
        &self.paths[e.name_off as usize..e.name_off as usize + e.name_len as usize]
    }
    /// Allocate `len` bytes in the data arena, reusing a freed range when one
    /// fits (issue #16: unlink/overwrite must not leak arena space forever).
    fn alloc_arena(&mut self, len: usize) -> Option<usize> {
        for i in 0..self.nfree_arena {
            if self.free_arena[i].len as usize >= len {
                let off = self.free_arena[i].off as usize;
                let old = self.free_arena[i].len as usize;
                if old > len {
                    self.free_arena[i] = FreeRange { off: (off + len) as u32, len: (old - len) as u32 };
                } else {
                    self.free_arena[i] = self.free_arena[self.nfree_arena - 1];
                    self.nfree_arena -= 1;
                }
                return Some(off);
            }
        }
        if self.arena_used + len > self.arena.len() { return None; }
        if self.quota_bytes != 0 && (self.arena_used + len) as u64 > self.quota_bytes { return None; }
        let off = self.arena_used;
        self.arena_used += len;
        Some(off)
    }
    fn free_arena_range(&mut self, off: usize, len: usize) {
        if len == 0 { return; }
        let (o, l) = (off as u32, len as u32);
        for i in 0..self.nfree_arena {
            let r = self.free_arena[i];
            if r.off + r.len == o { self.free_arena[i].len += l; return; }
            if o + l == r.off { self.free_arena[i].off = o; self.free_arena[i].len += l; return; }
        }
        if self.nfree_arena < self.free_arena.len() {
            self.free_arena[self.nfree_arena] = FreeRange { off: o, len: l };
            self.nfree_arena += 1;
        }
    }
    fn find_index(&self, path: &[u8]) -> Option<usize> {
        (0..MAX_ENTRIES).find(|&i| self.entries[i].used && self.name_of(&self.entries[i]) == path)
    }
    fn is_whiteout(&self, path: &[u8]) -> bool {
        matches!(self.find_index(path), Some(i) if self.entries[i].kind == KIND_WHITEOUT)
    }
    fn store_path(&mut self, path: &[u8]) -> Option<(u32, u32)> {
        // Reuse a freed range when one is big enough (issue #16: paths are
        // reclaimed on unlink/rename; without reuse the arena filled up).
        for i in 0..self.nfree {
            if self.free_paths[i].len as usize >= path.len() {
                let off = self.free_paths[i].off;
                let old_len = self.free_paths[i].len;
                if old_len as usize > path.len() {
                    self.free_paths[i] = FreeRange { off: off + path.len() as u32, len: old_len - path.len() as u32 };
                } else {
                    self.free_paths[i] = self.free_paths[self.nfree - 1];
                    self.nfree -= 1;
                }
                let o = off as usize;
                self.paths[o..o + path.len()].copy_from_slice(path);
                return Some((off, path.len() as u32));
            }
        }
        if self.path_used + path.len() > self.paths.len() { return None; }
        let off = self.path_used;
        self.paths[off..off + path.len()].copy_from_slice(path);
        self.path_used += path.len();
        Some((off as u32, path.len() as u32))
    }

    fn free_path(&mut self, off: u32, len: u32) {
        if len == 0 { return; }
        // Coalesce with an adjacent existing range (before/after), else add.
        for i in 0..self.nfree {
            let r = self.free_paths[i];
            if r.off + r.len == off {
                self.free_paths[i].len += len;
                return;
            }
            if off + len == r.off {
                self.free_paths[i].off = off;
                self.free_paths[i].len += len;
                return;
            }
        }
        if self.nfree < self.free_paths.len() {
            self.free_paths[self.nfree] = FreeRange { off, len };
            self.nfree += 1;
        }
    }
    fn alloc_entry(&self) -> Option<usize> { (0..MAX_ENTRIES).find(|&i| !self.entries[i].used) }
    fn set_entry(&mut self, path: &[u8], kind: u8, data: &[u8]) -> Result<(), u32> {
        let existing = self.find_index(path);
        if let Some(i) = existing {
            let old_off = self.entries[i].data_off;
            let old_len = self.entries[i].data_len;
            let data_off = self.alloc_arena(data.len()).ok_or(errno::ENOSPC)?;
            self.arena[data_off..data_off + data.len()].copy_from_slice(data);
            self.free_arena_range(old_off, old_len);
            let e = &mut self.entries[i];
            e.used = true; e.kind = kind; e.data_off = data_off; e.data_len = data.len();
            return Ok(());
        }
        if self.quota_entries != 0 && self.entries.iter().filter(|e| e.used).count() as u64 >= self.quota_entries {
            return Err(errno::ENOSPC);
        }
        let idx = self.alloc_entry().ok_or(errno::ENOSPC)?;
        let (o, l) = self.store_path(path).ok_or(errno::ENOSPC)?;
        let data_off = match self.alloc_arena(data.len()) {
            Some(v) => v,
            None => { self.free_path(o, l); return Err(errno::ENOSPC); }
        };
        self.arena[data_off..data_off + data.len()].copy_from_slice(data);
        self.entries[idx] = OvEnt { used: true, kind, mode: default_mode(kind), name_off: o, name_len: l, data_off, data_len: data.len() };
        Ok(())
    }
    fn set_kind_only(&mut self, path: &[u8], kind: u8) -> Result<(), u32> {
        let existing = self.find_index(path);
        if existing.is_none() && self.quota_entries != 0
            && self.entries.iter().filter(|e| e.used).count() as u64 >= self.quota_entries
        {
            return Err(errno::ENOSPC);
        }
        let idx = match existing { Some(i) => i, None => self.alloc_entry().ok_or(errno::ENOSPC)? };
        if !self.entries[idx].used {
            let (o, l) = self.store_path(path).ok_or(errno::ENOSPC)?;
            self.entries[idx] = OvEnt { used: true, kind, mode: default_mode(kind), name_off: o, name_len: l, data_off: 0, data_len: 0 };
        } else {
            let e = &mut self.entries[idx];
            e.used = true; e.kind = kind;
        }
        Ok(())
    }
    fn remove_entry(&mut self, path: &[u8]) {
        if let Some(i) = self.find_index(path) {
            let off = self.entries[i].name_off;
            let len = self.entries[i].name_len;
            let doff = self.entries[i].data_off;
            let dlen = self.entries[i].data_len;
            self.entries[i].used = false;
            self.free_path(off, len);
            self.free_arena_range(doff, dlen);
        }
    }
    fn hidden_by_ancestor(&self, canon: &[u8]) -> bool {
        (1..canon.len()).any(|i| canon[i] == b'/' && self.is_whiteout(&canon[..i]))
    }
    /// Bring `path` into the overlay (copying from the lower on first write).
    fn materialize(&mut self, path: &[u8]) -> Result<usize, u32> {
        if let Some(i) = self.find_index(path) { return Ok(i); }
        let (kind, size) = self.lower.stat(path)?;
        if kind == KIND_DIR { return Err(errno::EISDIR); }
        let size = size as usize;
        let start = self.alloc_arena(size).ok_or(errno::ENOSPC)?;
        let mut tmp = [0u8; 4096];
        let mut done = 0usize;
        while done < size {
            let want = core::cmp::min(tmp.len(), size - done);
            match self.lower.read_at(path, done, &mut tmp[..want]) {
                Ok(0) => break,
                Ok(n) => { self.arena[start + done..start + done + n].copy_from_slice(&tmp[..n]); done += n; }
                Err(e) => return Err(e),
            }
        }
        if done < size {
            // The lower returned fewer bytes than stat reported: return the
            // unused tail to the free list.
            self.free_arena_range(start + done, size - done);
        }
        let idx = match self.alloc_entry() {
            Some(v) => v,
            None => { self.free_arena_range(start, done); return Err(errno::ENOSPC); }
        };
        let (o, l) = match self.store_path(path) {
            Some(v) => v,
            None => { self.free_arena_range(start, done); self.entries[idx].used = false; return Err(errno::ENOSPC); }
        };
        self.entries[idx] = OvEnt { used: true, kind, mode: default_mode(kind), name_off: o, name_len: l, data_off: start, data_len: done };
        Ok(idx)
    }
    fn lower_has_dir(&mut self, canon: &[u8]) -> bool {
        matches!(self.lower.stat(canon), Ok((KIND_DIR, _)))
    }

    /// Serialize the overlay into `out` as `CUBELAYER1` (same record layout
    /// as linuxserver's upper overlay dump, see the easy-os-zone image builder):
    /// `[u8 magic[10]="CUBELAYER1"][u32 count]` then per entry
    /// `[u16 path_len][path][u8 kind][u32 mode][u32 data_len][data]`.
    /// Whiteouts are exported as `kind = KIND_WHITEOUT` with empty data so a
    /// builder can remove the corresponding lower path. Returns bytes written
    /// or 0 when `out` is too small (issue #16: OP_DUMP_OVERLAY).
    pub fn dump_upper(&self, out: &mut [u8]) -> usize {
        let mut n = 0usize;
        for i in 0..MAX_ENTRIES { if self.entries[i].used { n += 1; } }
        let mut need = 14usize;
        for i in 0..MAX_ENTRIES {
            let e = self.entries[i];
            if !e.used { continue; }
            let data_len = if e.kind == KIND_WHITEOUT { 0 } else { e.data_len };
            need += 2 + e.name_len as usize + 1 + 4 + 4 + data_len;
        }
        if need > out.len() { return 0; }
        out[0..10].copy_from_slice(b"CUBELAYER1");
        out[10..14].copy_from_slice(&(n as u32).to_le_bytes());
        let mut o = 14usize;
        for i in 0..MAX_ENTRIES {
            let e = self.entries[i];
            if !e.used { continue; }
            let name = self.name_of(&e);
            let pl = name.len() as u16;
            out[o..o + 2].copy_from_slice(&pl.to_le_bytes()); o += 2;
            out[o..o + name.len()].copy_from_slice(name); o += name.len();
            out[o] = e.kind; o += 1;
            let perm: u32 = if e.mode == 0 { default_mode(e.kind) as u32 } else { e.mode as u32 };
            let mode: u32 = match e.kind {
                KIND_DIR => 0o040000 | (perm & 0o7777),
                KIND_SYMLINK => 0o120000 | (perm & 0o7777),
                KIND_WHITEOUT => 0,
                _ => 0o100000 | (perm & 0o7777),
            };
            out[o..o + 4].copy_from_slice(&mode.to_le_bytes()); o += 4;
            let data_len = if e.kind == KIND_WHITEOUT { 0 } else { e.data_len };
            out[o..o + 4].copy_from_slice(&(data_len as u32).to_le_bytes()); o += 4;
            if data_len > 0 {
                out[o..o + data_len].copy_from_slice(&self.arena[e.data_off..e.data_off + data_len]);
                o += data_len;
            }
        }
        o
    }

    /// Persist the overlay to `path` on the lower backend when it is
    /// writable (e.g. minixfsd): dump CUBELAYER1 into `scratch`, write it to
    /// the lower, truncate to its length and stamp the mtime.
    pub fn sync_to_lower(&mut self, path: &[u8], now_ns: u64, scratch: &mut [u8]) -> Result<usize, u32> {
        let n = self.dump_upper(scratch);
        if n == 0 { return Err(errno::ENOSPC); }
        self.lower.write_at(path, 0, &scratch[..n])?;
        self.lower.truncate(path, n)?;
        let _ = self.lower.set_mtime(path, now_ns);
        Ok(n)
    }

    /// Restore a persisted overlay from `path` on the lower backend: read the
    /// CUBELAYER1 dump into `scratch` and replay every entry (dirs, files,
    /// symlinks, whiteouts) into this overlay.
    pub fn restore_from_lower(&mut self, path: &[u8], scratch: &mut [u8]) -> Result<usize, u32> {
        let n = self.lower.read_at(path, 0, scratch)?;
        if n < 14 || &scratch[0..10] != b"CUBELAYER1" { return Err(errno::EINVAL); }
        let count = u32::from_le_bytes(scratch[10..14].try_into().unwrap()) as usize;
        let mut o = 14usize;
        let mut applied = 0usize;
        for _ in 0..count {
            if o + 2 > n { break; }
            let pl = u16::from_le_bytes(scratch[o..o + 2].try_into().unwrap()) as usize; o += 2;
            if o + pl + 9 > n { break; }
            let pathb = &scratch[o..o + pl]; o += pl;
            let kind = scratch[o]; o += 1;
            let mode = u32::from_le_bytes(scratch[o..o + 4].try_into().unwrap()); o += 4;
            let dl = u32::from_le_bytes(scratch[o..o + 4].try_into().unwrap()) as usize; o += 4;
            if o + dl > n { break; }
            let data = &scratch[o..o + dl]; o += dl;
            // Replay through the Overlay's own write path (the Lower impl).
            match kind {
                KIND_DIR => { let _ = self.mkdir(pathb); }
                KIND_WHITEOUT => { let _ = self.unlink(pathb); }
                KIND_SYMLINK => { let _ = self.symlink(pathb, data); }
                _ => {
                    let parent = fs::parent(pathb);
                    if parent.len() > 1 { let _ = self.mkdir(parent); }
                    if self.write_at(pathb, 0, data).is_ok() {
                        let _ = self.truncate(pathb, data.len());
                    }
                }
            }
            if kind != KIND_WHITEOUT && mode != 0 {
                let _ = Lower::chmod(self, pathb, (mode & 0o7777) as u16);
            }
            applied += 1;
        }
        Ok(applied)
    }

    /// Change permission bits (P2-5, `OP_CHMOD`). A lower entry is copied up
    /// first (files via `materialize`, dirs/symlinks as an overlay entry of
    /// the same kind) so the new mode is stored in the overlay and exported
    /// in CUBELAYER1. Returns ENOENT when the path does not exist.
    pub fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        let (kind, _) = self.stat(canon)?;
        if kind == KIND_WHITEOUT { return Err(errno::ENOENT); }
        let idx = if kind == KIND_FILE {
            self.materialize(canon)?
        } else {
            if self.find_index(canon).is_none() { self.set_kind_only(canon, kind)?; }
            self.find_index(canon).ok_or(errno::ENOENT)?
        };
        self.entries[idx].mode = (mode & 0o7777) | (default_mode(kind) & 0o7000);
        Ok(())
    }

    /// Permission bits of `path` (0 when the entry is in the lower only and
    /// its mode is unknown to the overlay; defaults for overlay entries).
    pub fn mode_of(&mut self, path: &[u8]) -> Option<u16> {
        let (p, n) = fs::norm_path(path)?;
        let canon = &p[..n];
        let i = self.find_index(canon)?;
        let e = self.entries[i];
        Some(if e.mode == 0 { default_mode(e.kind) } else { e.mode })
    }

    /// statfs fields (P2-5, `OP_STATFS`):
    ///   0 = total arena bytes, 1 = arena used, 2 = arena free,
    ///   3 = used overlay entries, 4 = max overlay entries,
    ///   5 = total path bytes, 6 = path bytes used.
    pub fn statfs_field(&self, field: u8) -> u64 {
        let entries_used = self.entries.iter().filter(|e| e.used).count() as u64;
        match field {
            0 => self.arena.len() as u64,
            1 => self.arena_used as u64,
            2 => (self.arena.len() - self.arena_used) as u64,
            3 => entries_used,
            4 => MAX_ENTRIES as u64,
            5 => self.paths.len() as u64,
            6 => self.path_used as u64,
            _ => 0,
        }
    }

    /// Advisory lock (P0-2): `op` 1 = shared, 2 = exclusive, 3 = unlock.
    /// Locks are keyed by canonical path and owner badge. A shared lock may
    /// coexist with other shared locks; an exclusive lock conflicts with any
    /// other owner's lock (shared or exclusive) -> EAGAIN. Unlock only
    /// releases the caller's own lock.
    pub fn flock(&mut self, path: &[u8], owner: u64, op: u8) -> Result<u64, u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if self.stat(canon).is_err() { return Err(errno::ENOENT); }
        // Drop this owner's previous lock on the same path (upgrade/downgrade).
        for i in 0..self.locks.len() {
            let l = self.locks[i];
            if l.used && l.owner == owner && &self.paths[l.path_off as usize..l.path_off as usize + l.path_len as usize] == canon {
                self.locks[i].used = false;
            }
        }
        if op == 3 { return Ok(0); }
        let want_excl = op == 2;
        if op != 1 && op != 2 { return Err(errno::EINVAL); }
        for i in 0..self.locks.len() {
            let l = self.locks[i];
            if !l.used { continue; }
            if &self.paths[l.path_off as usize..l.path_off as usize + l.path_len as usize] != canon { continue; }
            if l.owner == owner { continue; }
            if want_excl || l.kind == 2 { return Err(errno::EAGAIN); }
        }
        // Find a free lock slot; store the canonical path in the path arena.
        let mut slot = None;
        for i in 0..self.locks.len() { if !self.locks[i].used { slot = Some(i); break; } }
        let idx = slot.ok_or(errno::ENOSPC)?;
        let (po, pl) = self.store_path(canon).ok_or(errno::ENOSPC)?;
        self.locks[idx] = FileLock { used: true, kind: if want_excl { 2 } else { 1 }, owner, path_off: po, path_len: pl };
        Ok(0)
    }

    /// Quota (P0-2): field 0 = max data bytes, 1 = max entries. `limit` 0 =
    /// query; returns the effective limit (0 = unlimited). The overlay cannot
    /// shrink below current usage (the new limit still applies to growth).
    pub fn quota(&mut self, field: u8, limit: u64) -> u64 {
        match field {
            0 => { if limit != 0 || self.quota_bytes == 0 { self.quota_bytes = limit; } self.quota_bytes }
            1 => { if limit != 0 || self.quota_entries == 0 { self.quota_entries = limit; } self.quota_entries }
            _ => 0,
        }
    }

    /// Create a symlink `path -> target` in the overlay (issue #22). Fails
    /// with EEXIST when `path` already exists (overlay or lower), ENOENT when
    /// the parent directory is missing, ENOTDIR when the parent is a file.
    pub fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if canon == b"/" { return Err(errno::EEXIST); }
        if self.find_index(canon).is_some() { return Err(errno::EEXIST); }
        if self.hidden_by_ancestor(canon) { return Err(errno::ENOENT); }
        if self.lower.stat(canon).is_ok() { return Err(errno::EEXIST); }
        match self.stat(fs::parent(canon))? {
            (KIND_DIR, _) => {}
            _ => return Err(errno::ENOTDIR),
        }
        // A lower entry at the same path is shadowed by the overlay entry.
        self.set_entry(canon, KIND_SYMLINK, target)
    }
}

impl<L: Lower> Lower for Overlay<L> {
    fn dump_overlay(&mut self, out: &mut [u8]) -> Option<usize> { Some(self.dump_upper(out)) }
    fn sync_overlay(&mut self, path: &[u8], now_ns: u64, scratch: &mut [u8]) -> Result<usize, u32> {
        Overlay::sync_to_lower(self, path, now_ns, scratch)
    }
    fn restore_overlay(&mut self, path: &[u8], scratch: &mut [u8]) -> Result<usize, u32> {
        Overlay::restore_from_lower(self, path, scratch)
    }
    fn symlink(&mut self, path: &[u8], target: &[u8]) -> Result<(), u32> { Overlay::symlink(self, path, target) }
    fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), u32> { Overlay::chmod(self, path, mode) }
    fn statfs(&self, field: u8) -> Option<u64> { Some(self.statfs_field(field)) }
    fn flock(&mut self, path: &[u8], owner: u64, op: u8) -> Result<u64, u32> { Overlay::flock(self, path, owner, op) }
    fn quota(&mut self, field: u8, limit: u64) -> u64 { Overlay::quota(self, field, limit) }

    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if let Some(i) = self.find_index(canon) {
            let e = self.entries[i];
            return match e.kind {
                KIND_WHITEOUT => Err(errno::ENOENT),
                KIND_DIR => Ok((KIND_DIR, 0)),
                k => Ok((k, e.data_len as u64)),
            };
        }
        if self.hidden_by_ancestor(canon) { return Err(errno::ENOENT); }
        self.lower.stat(canon)
    }

    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if let Some(i) = self.find_index(canon) {
            let e = self.entries[i];
            if e.kind == KIND_WHITEOUT { return Err(errno::ENOENT); }
            if e.kind == KIND_DIR { return Err(errno::EISDIR); }
            let d = &self.arena[e.data_off..e.data_off + e.data_len];
            if off >= d.len() { return Ok(0); }
            let k = core::cmp::min(out.len(), d.len() - off);
            out[..k].copy_from_slice(&d[off..off + k]);
            return Ok(k);
        }
        if self.hidden_by_ancestor(canon) { return Err(errno::ENOENT); }
        self.lower.read_at(canon, off, out)
    }

    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if let Some(i) = self.find_index(canon) {
            let e = self.entries[i];
            if e.kind != KIND_SYMLINK { return Err(errno::EINVAL); }
            let d = &self.arena[e.data_off..e.data_off + e.data_len];
            let k = core::cmp::min(out.len(), d.len());
            out[..k].copy_from_slice(&d[..k]);
            return Ok(k);
        }
        self.lower.readlink(canon, out)
    }

    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if self.hidden_by_ancestor(canon) { return Err(errno::ENOENT); }
        let overlay_dir = matches!(self.find_index(canon), Some(i) if self.entries[i].kind == KIND_DIR);
        let lower_dir = self.lower_has_dir(canon);
        if !overlay_dir && !lower_dir { return Err(errno::ENOENT); }
        let mut w = 0usize;
        // Build an overlay set of full child paths that shadow lower names.
        let overlay_shadows = |ov: &Self, full: &[u8]| -> bool {
            ov.find_index(full).is_some()
        };
        if lower_dir {
            let mut lbuf = [0u8; 4096];
            if let Ok(nread) = self.lower.readdir(canon, &mut lbuf) {
                let mut o = 0usize;
                while o + 2 <= nread {
                    let k = lbuf[o];
                    let l = lbuf[o + 1] as usize;
                    if o + 2 + l > nread { break; }
                    let name = &lbuf[o + 2..o + 2 + l];
                    let mut full = [0u8; PATH_MAX];
                    let fl = if canon == b"/" { 0 } else { canon.len() };
                    full[..fl].copy_from_slice(&canon[..fl.min(canon.len())]);
                    if fl + 1 + l >= PATH_MAX { o += 2 + l; continue; }
                    full[fl] = b'/';
                    full[fl + 1..fl + 1 + l].copy_from_slice(name);
                    if !overlay_shadows(self, &full[..fl + 1 + l]) {
                        if w + 2 + l > out.len() { return Ok(w); }
                        out[w] = k; out[w + 1] = l as u8;
                        out[w + 2..w + 2 + l].copy_from_slice(name);
                        w += 2 + l;
                    }
                    o += 2 + l;
                }
            }
        }
        for i in 0..MAX_ENTRIES {
            let e = self.entries[i];
            if !e.used || e.kind == KIND_WHITEOUT { continue; }
            let ep = self.name_of(&e);
            let par = fs::parent(ep);
            let name = fs::basename(ep);
            if par != canon || name.is_empty() || name.len() > 255 { continue; }
            if w + 2 + name.len() > out.len() { return Ok(w); }
            out[w] = e.kind; out[w + 1] = name.len() as u8;
            out[w + 2..w + 2 + name.len()].copy_from_slice(name);
            w += 2 + name.len();
        }
        Ok(w)
    }

    fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if canon == b"/" { return Err(errno::EISDIR); }
        if matches!(self.find_index(canon), Some(i) if self.entries[i].kind == KIND_DIR) { return Err(errno::EISDIR); }
        // Create a new file: the parent must be an existing directory.
        if self.find_index(canon).is_none() && self.lower.stat(canon).is_err() {
            if self.hidden_by_ancestor(canon) { return Err(errno::ENOENT); }
            match self.stat(fs::parent(canon))? {
                (KIND_DIR, _) => {}
                _ => return Err(errno::ENOTDIR),
            }
            self.set_kind_only(canon, KIND_FILE)?;
        }
        let idx = self.materialize(canon)?;
        let e = self.entries[idx];
        let end = off + data.len();
        let need = core::cmp::max(e.data_len, end);
        let can_grow = e.data_off + e.data_len == self.arena_used;
        let new_off;
        if can_grow {
            if e.data_off + need > self.arena.len() { return Err(errno::ENOSPC); }
            new_off = e.data_off;
            self.arena_used = e.data_off + need;
        } else {
            let s = match self.alloc_arena(need) { Some(v) => v, None => return Err(errno::ENOSPC) };
            for k in 0..e.data_len { self.arena[s + k] = self.arena[e.data_off + k]; }
            self.free_arena_range(e.data_off, e.data_len);
            new_off = s;
        }
        for k in e.data_len..need { self.arena[new_off + k] = 0; }
        self.arena[new_off + off..new_off + off + data.len()].copy_from_slice(data);
        let e = &mut self.entries[idx];
        e.data_off = new_off; e.data_len = need; e.kind = KIND_FILE;
        Ok(data.len())
    }

    fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        let idx = self.materialize(canon)?;
        let e = self.entries[idx];
        if len <= e.data_len {
            self.entries[idx].data_len = len;
        } else {
            let s = match self.alloc_arena(len) { Some(v) => v, None => return Err(errno::ENOSPC) };
            for k in 0..e.data_len { self.arena[s + k] = self.arena[e.data_off + k]; }
            for k in e.data_len..len { self.arena[s + k] = 0; }
            self.free_arena_range(e.data_off, e.data_len);
            self.entries[idx].data_off = s;
            self.entries[idx].data_len = len;
        }
        Ok(())
    }

    fn mkdir(&mut self, path: &[u8]) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if canon == b"/" || self.stat(canon).is_ok() { return Err(errno::EEXIST); }
        match self.stat(fs::parent(canon))? {
            (KIND_DIR, _) => {}
            _ => return Err(errno::ENOTDIR),
        }
        self.set_kind_only(canon, KIND_DIR)
    }

    fn unlink(&mut self, path: &[u8]) -> Result<(), u32> {
        let (p, n) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &p[..n];
        if canon == b"/" { return Err(errno::EBUSY); }
        let (kind, _) = self.stat(canon)?;
        if kind == KIND_DIR {
            let mut buf = [0u8; 512];
            if self.readdir(canon, &mut buf)? > 0 { return Err(errno::ENOTEMPTY); }
        }
        let in_overlay = self.find_index(canon).is_some();
        let in_lower = self.lower.stat(canon).is_ok();
        if in_overlay { self.remove_entry(canon); }
        if in_lower { self.set_kind_only(canon, KIND_WHITEOUT)?; }
        if !in_overlay && !in_lower { return Err(errno::ENOENT); }
        Ok(())
    }

    fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), u32> {
        let (fp, fn_) = fs::norm_path(from).ok_or(errno::ENAMETOOLONG)?;
        let (tp, tn) = fs::norm_path(to).ok_or(errno::ENAMETOOLONG)?;
        let fcanon = &fp[..fn_];
        let tcanon = &tp[..tn];
        let (kind, size) = self.stat(fcanon)?;
        if kind == KIND_DIR {
            // Issue #22: directory rename (linuxserver rename(2) / desktop
            // sessions). The directory and every overlay entry below it are
            // rewritten from `fcanon` to `tcanon`; a lower directory is
            // materialised as an overlay directory first so it can be renamed.
            if tcanon == fcanon { return Ok(()); }
            if self.find_index(tcanon).is_some() || self.lower.stat(tcanon).is_ok() {
                self.unlink(tcanon)?;
            }
            if self.find_index(fcanon).is_none() {
                self.set_kind_only(fcanon, KIND_DIR)?;
            }
            let fl = fcanon.len();
            let tl = tcanon.len();
            // Snapshot (path, kind, data) of entries under the source dir.
            let mut moved: [([u8; PATH_MAX], u8, usize, usize); 64] =
                [([0u8; PATH_MAX], 0, 0, 0); 64];
            let mut nm = 0usize;
            for i in 0..MAX_ENTRIES {
                let e = self.entries[i];
                if !e.used { continue; }
                let ep = self.name_of(&e);
                if ep == fcanon || (ep.len() > fl && ep.starts_with(fcanon) && ep[fl] == b'/') {
                    if nm < moved.len() && ep.len() - fl + tl < PATH_MAX {
                        moved[nm].0[..tl].copy_from_slice(tcanon);
                        let rest = &ep[fl..];
                        moved[nm].0[tl..tl + rest.len()].copy_from_slice(rest);
                        moved[nm].1 = e.kind;
                        moved[nm].2 = e.data_off;
                        moved[nm].3 = e.data_len;
                        nm += 1;
                    }
                }
            }
            if nm == 0 { return Err(errno::ENOENT); }
            // Remove the source entries (freeing paths/data) then re-add under
            // the destination prefix. Copy data before removal (remove_entry
            // frees the arena range, so copy into a temporary buffer first).
            let mut tmp = [0u8; 64 * 1024];
            let mut data_spans: [([u8; PATH_MAX], u8, usize, usize); 64] =
                [([0u8; PATH_MAX], 0, 0, 0); 64];
            let mut total = 0usize;
            for k in 0..nm {
                let (_, kind2, off, len) = moved[k];
                if total + len > tmp.len() { return Err(errno::ENOSPC); }
                data_spans[k] = (moved[k].0, kind2, total, len);
                if len > 0 {
                    tmp[total..total + len].copy_from_slice(&self.arena[off..off + len]);
                }
                total += len;
            }
            // Remove the source entries. Note: set_entry() below reuses the
            // freed path/arena ranges, so remove them by original source path.
            for i in 0..MAX_ENTRIES {
                let e = self.entries[i];
                if !e.used { continue; }
                let ep = self.name_of(&e);
                let is_src = ep == fcanon || (ep.len() > fl && ep.starts_with(fcanon) && ep[fl] == b'/');
                if is_src {
                    let path_copy = {
                        let mut buf = [0u8; PATH_MAX];
                        buf[..ep.len()].copy_from_slice(ep);
                        (buf, ep.len())
                    };
                    self.remove_entry(&path_copy.0[..path_copy.1]);
                }
            }
            for k in 0..nm {
                let (p, kind2, doff, dlen) = data_spans[k];
                let plen = {
                    let mut l = 0usize;
                    while l < PATH_MAX && p[l] != 0 { l += 1; }
                    l
                };
                self.set_entry(&p[..plen], kind2, &tmp[doff..doff + dlen])?;
            }
            if self.lower.stat(fcanon).is_ok() {
                // A lower directory cannot be moved; whiteout the old path so
                // the lower tree does not remain visible under the old name.
                self.set_kind_only(fcanon, KIND_WHITEOUT)?;
            }
            return Ok(());
        }
        let mut buf = [0u8; 64 * 1024];
        let len;
        if kind == KIND_SYMLINK {
            len = self.readlink(fcanon, &mut buf)?;
        } else {
            let idx = self.materialize(fcanon)?;
            let e = self.entries[idx];
            if e.data_len > buf.len() { return Err(errno::EFBIG); }
            buf[..e.data_len].copy_from_slice(&self.arena[e.data_off..e.data_off + e.data_len]);
            len = e.data_len;
        }
        let _ = size;
        if self.stat(tcanon).is_ok() {
            self.unlink(tcanon)?;
        }
        self.set_entry(tcanon, kind, &buf[..len])?;
        if self.find_index(fcanon).is_some() { self.remove_entry(fcanon); }
        if self.lower.stat(fcanon).is_ok() { self.set_kind_only(fcanon, KIND_WHITEOUT)?; }
        Ok(())
    }
}

const _: u8 = KIND_WHITEOUT;
const _: u8 = KIND_SYMLINK;

#[cfg(test)]
mod tests_host;
