//! store — ring-3 persistent content-addressed store + boot generation server.
//!
//! Owns a block-device region (a Frame granted at startup, mapped RW) split by
//! `easy_svc::store::Layout` into the boot (A/B manifests + current pointer),
//! store (immutable content-addressed entries) and data regions. Serves the
//! generation/store wire protocol (see `dispatch`): inline chunked reads and
//! writes so no shared memory or capability transfer is needed.
#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easy_svc::store::*;
use easyrt as e;

/// Maximum inline data words in one request/reply.
pub const MAX_DATA_WORDS: usize = 112;

use easy_svc::store::STAGE_MAX;

/// `OP_GET_FRAME` (0x81): read `len` bytes of `hash` at `off` directly into a
/// caller-supplied Frame (extra cap 0), mapped in the store's VSpace. Used by
/// fs services to pull rootfs pages from the disk without per-chunk IPC.
pub const OP_GET_FRAME: u32 = easy_svc::store::OP_GET_FRAME;
/// Fixed VA in the store's VSpace where the caller's Frame is mapped.
pub const STORE_FRAME_VA: u64 = easy_svc::store::STORE_FRAME_VA;
/// Dedicated CNode slot that owns the cached OP_GET_FRAME Frame cap once it
/// has been moved out of the kernel receive slot (`easy_svc::ipc::RECV_SLOT`).
/// Keeping the cap (and its mapping at STORE_FRAME_VA) across requests avoids a
/// Page_Map + Page_Unmap pair per request (issue #24).
pub const STORE_FRAME_SLOT: u64 = 129;

/// The ring-3 `store` server's disk: a real virtio-blk device (blocks) or a
/// host-test memory buffer (`Disk`). Both implement `easy_svc::store::BlockDev`.
pub struct StoreServer<'a> {
    pub disk: &'a mut dyn BlockDev,
    pub layout: Layout,
    pub boot: Boot,
    pub cs: ContentStore,
    pub put_hash: u64,
    pub put_len: usize,
    /// Streaming `OP_PUT` state: bytes received so far and the partial block.
    pub put_off: u64,
    pub put_partial: [u8; BLOCK],
    pub put_partial_len: usize,
    pub put_start: u32,
    pub put_blocks_total: u32,
    /// Cached OP_GET_FRAME mapping (issue #24): slot of the Frame cap mapped
    /// at STORE_FRAME_VA (0 = none) and its physical address. A request that
    /// passes the same Frame again (fs-image always reuses its 2 MiB window)
    /// reuses the mapping instead of Page_Unmap + Page_Map.
    pub frame_cap: u64,
    pub frame_pa: u64,
}

/// Staging buffers kept in BSS (not on the server task's user stack).
static mut STAGE: [u8; STAGE_MAX] = [0u8; STAGE_MAX];
#[allow(dead_code)]
static mut PUT_BUF: [u8; STAGE_MAX] = [0u8; STAGE_MAX];

impl<'a> StoreServer<'a> {
    /// Create the server over an existing block device (`&mut dyn BlockDev`).
    pub unsafe fn from_dev(disk: &'a mut dyn BlockDev) -> Option<StoreServer<'a>> {
        let layout = match Layout::read(disk) {
            // A valid superblock's regions win as long as they fit the device.
            Some(l) if (l.total_blocks as usize) <= disk.blocks()
                && (l.data_start + l.data_blocks) <= l.total_blocks => l,
            _ => {
                let total = disk.blocks() as u32;
                // boot 512 blocks (~255-block A/B slots), store 1024 blocks.
                let l = Layout::compute(total, 512, 1024)?;
                l.write(disk);
                l
            }
        };
        let boot = Boot::new(&layout);
        let cs = ContentStore::new(&layout);
        let srv = StoreServer {
            disk, layout, boot, cs,
            put_hash: 0,
            put_len: 0,
            put_off: 0,
            put_partial: [0u8; BLOCK],
            put_partial_len: 0,
            put_start: 0,
            put_blocks_total: 0,
            frame_cap: 0,
            frame_pa: 0,
        };
        // Format an unformatted store region.
        if srv.cs.count(srv.disk) == 0 && srv.cs.len(srv.disk, 0).is_none() {
            let mut probe = [0u8; BLOCK];
            let ok = srv.disk.read(srv.cs.start as usize, &mut probe);
            if !ok || &probe[0..8] != MAGIC_STORE {
                srv.cs.format(srv.disk);
            }
        }
        Some(srv)
    }

    /// Handle one decoded request. `words` is the full message; `reply` is
    /// filled with the reply words (first word is the status/count).
    /// Returns the number of reply words (at least 1).
    pub fn dispatch(&mut self, op: u32, words: &[u64], reply: &mut [u64]) -> usize {
        if reply.is_empty() { return 0; }
        reply[0] = 0;
        let w = |i: usize| -> u64 { if i < words.len() { words[i] } else { 0 } };
        match op {
            OP_INFO => {
                reply[0] = self.disk.blocks() as u64;
                if reply.len() > 1 { reply[1] = self.cs.free_blocks(&mut *self.disk) as u64; }
                if reply.len() > 2 { reply[2] = self.cs.count(&mut *self.disk) as u64; }
                3
            }
            OP_GET => {
                let hash = w(0);
                let off = w(1);
                let max = (reply.len().saturating_sub(1)).min(MAX_DATA_WORDS) * 8;
                let want = (w(2) as usize).min(max);
                let mut tmp = [0u8; MAX_DATA_WORDS * 8];
                match self.cs.read(&mut *self.disk, hash, off as usize, &mut tmp[..want]) {
                    Ok(n) => {
                        reply[0] = n as u64;
                        let bytes = unsafe {
                            core::slice::from_raw_parts_mut(reply.as_mut_ptr().add(1) as *mut u8, n)
                        };
                        bytes.copy_from_slice(&tmp[..n]);
                        1 + (n + 7) / 8
                    }
                    Err(e) => { reply[0] = 1u64 << 63 | e as u64; 1 }
                }
            }
            OP_PUT => {
                let hash = w(0);
                let off = w(1);
                let total = w(2);
                let nwords = w(3) as usize;
                let n_raw = nwords * 8;
                if total == 0 || off > total || nwords == 0 {
                    reply[0] = 1u64 << 63 | E_INVAL as u64;
                    return 1;
                }
                let n = ((total - off).min(n_raw as u64)) as usize;
                let src = unsafe {
                    core::slice::from_raw_parts(words.as_ptr().add(4) as *const u8, n)
                };
                if off == 0 {
                    // Reserve the store region for `total` bytes (no whole-object
                    // staging buffer): index slot + contiguous data blocks.
                    match self.cs.begin_put(&mut *self.disk, hash, total) {
                        Ok((start, blocks)) => {
                            self.put_hash = hash;
                            self.put_len = total as usize;
                            self.put_off = 0;
                            self.put_partial_len = 0;
                            self.put_start = start;
                            self.put_blocks_total = blocks;
                        }
                        Err(e) => { reply[0] = 1u64 << 63 | e as u64; return 1; }
                    }
                }
                if self.put_hash != hash || self.put_off != off {
                    reply[0] = 1u64 << 63 | E_INVAL as u64;
                    return 1;
                }
                // Append bytes, writing complete blocks as they fill.
                let mut consumed = 0usize;
                while consumed < n {
                    let space = BLOCK - self.put_partial_len;
                    let take = (n - consumed).min(space);
                    self.put_partial[self.put_partial_len..self.put_partial_len + take]
                        .copy_from_slice(&src[consumed..consumed + take]);
                    self.put_partial_len += take;
                    consumed += take;
                    if self.put_partial_len == BLOCK {
                        let blk = self.put_off / BLOCK as u64;
                        if blk >= self.put_blocks_total as u64
                            || !(*self.disk).write((self.cs.start + self.put_start + blk as u32) as usize, &self.put_partial)
                        {
                            reply[0] = 1u64 << 63 | E_IO as u64;
                            return 1;
                        }
                        self.put_partial_len = 0;
                        self.put_off += BLOCK as u64;
                    }
                }
                self.put_off = off + n as u64;
                if self.put_off == total {
                    // Flush a trailing partial block (zero-padded).
                    if self.put_partial_len > 0 {
                        let blk = self.put_off / BLOCK as u64;
                        if blk >= self.put_blocks_total as u64
                            || !(*self.disk).write((self.cs.start + self.put_start + blk as u32) as usize, &self.put_partial)
                        {
                            reply[0] = 1u64 << 63 | E_IO as u64;
                            return 1;
                        }
                        self.put_partial_len = 0;
                    }
                    match self.cs.finish_put(&mut *self.disk, hash, self.put_off) {
                        Ok(()) => reply[0] = self.put_off,
                        Err(e) => reply[0] = 1u64 << 63 | e as u64,
                    }
                } else {
                    reply[0] = self.put_off;
                }
                1
            }
            OP_GET_FRAME => {
                let hash = w(0);
                let off = w(1) as usize;
                let len = w(2) as usize;
                // Optional word 3 = destination offset inside the received
                // frame (default 0). The frame is a 4 KiB or 2 MiB Frame cap.
                let dst_off = if words.len() > 3 { w(3) as usize } else { 0 };
                if len == 0 || dst_off.saturating_add(len) > (2 << 20) {
                    reply[0] = 1u64 << 63 | E_INVAL as u64;
                    return 1;
                }
                // The kernel installed the caller's Frame cap into RECV_SLOT.
                // Keep it mapped across requests (issue #24): if it is the
                // same physical frame as the cached one, drop the duplicate
                // (unmapped) cap and reuse the existing mapping; otherwise
                // unmap/delete the old cached cap (deleting a mapped Frame cap
                // finalises its mapping) and map the new one, then move it out
                // of RECV_SLOT so the next receive can install a new cap.
                use easy_svc::ipc::RECV_SLOT;
                let in_slot = RECV_SLOT;
                if unsafe { e::debug_cap_identify(in_slot) } != 1 {
                    reply[0] = 1u64 << 63 | E_INVAL as u64;
                    return 1;
                }
                let pa = match unsafe { e::frame_get_address(in_slot) } {
                    Ok(p) => p,
                    Err(_) => { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                };
                if self.frame_cap != 0 && self.frame_pa == pa {
                    unsafe { let _ = e::cnode_delete(in_slot, e::ROOT_DEPTH as u64); }
                } else {
                    if self.frame_cap != 0 {
                        unsafe {
                            let _ = e::frame_unmap(self.frame_cap);
                            let _ = e::cnode_delete(self.frame_cap, e::ROOT_DEPTH as u64);
                        }
                        self.frame_cap = 0;
                    }
                    match unsafe { easy_svc::caps::frame_map(in_slot, e::SELF_VSPACE, STORE_FRAME_VA, e::CAP_READ_WRITE, 0) } {
                        Ok(()) => {}
                        Err(_) => { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                    }
                    match unsafe {
                        e::cnode_move(STORE_FRAME_SLOT, e::ROOT_DEPTH as u64,
                                      e::SELF_CNODE, in_slot, e::ROOT_DEPTH as u64, e::SELF_CNODE)
                    } {
                        Ok(()) => { self.frame_cap = STORE_FRAME_SLOT; self.frame_pa = pa; }
                        Err(_) => {
                            unsafe {
                                let _ = e::frame_unmap(in_slot);
                                let _ = e::cnode_delete(in_slot, e::ROOT_DEPTH as u64);
                            }
                            reply[0] = 1u64 << 63 | E_IO as u64;
                            return 1;
                        }
                    }
                }
                let out = unsafe {
                    core::slice::from_raw_parts_mut((STORE_FRAME_VA as *mut u8).add(dst_off), len)
                };
                let r = self.cs.read(&mut *self.disk, hash, off, out);
                match r {
                    Ok(n) => reply[0] = n as u64,
                    Err(e) => reply[0] = 1u64 << 63 | e as u64,
                }
                1
            }
            OP_LIST => {
                let start = w(0) as usize;
                let max = (reply.len().saturating_sub(1)).min(MAX_DATA_WORDS) / 2;
                let mut list = [0u8; MAX_DATA_WORDS * 8];
                let n = self.cs.list(&mut *self.disk, &mut list);
                let mut out = 0usize;
                for i in start..n {
                    if out >= max { break; }
                    reply[1 + out * 2] = get64(&list, i * 16);
                    reply[1 + out * 2 + 1] = get64(&list, i * 16 + 8);
                    out += 1;
                }
                reply[0] = out as u64;
                1 + out * 2
            }
            OP_GC => {
                let n = (w(0) as usize).min(16);
                let mut keep = [0u64; 16];
                for i in 0..n { keep[i] = w(1 + i); }
                match self.cs.gc(&mut *self.disk, &keep[..n]) {
                    Ok(rem) => { reply[0] = rem as u64; 1 }
                    Err(e) => { reply[0] = 1u64 << 63 | e as u64; 1 }
                }
            }
            OP_GEN_CURRENT => {
                match self.boot.current(&mut *self.disk) {
                    Some((gen, slot)) => {
                        reply[0] = 1;
                        reply[1] = gen;
                        reply[2] = slot as u64;
                        let (_, len, ok) = self.boot.read_slot(&mut *self.disk, slot).unwrap_or((0, 0, false));
                        reply[3] = len as u64;
                        reply[4] = if ok { 1 } else { 0 };
                        5
                    }
                    None => { reply[0] = 0; 1 }
                }
            }
            OP_GEN_READ => {
                let off = w(0) as usize;
                let want = (w(1) as usize).min(MAX_DATA_WORDS * 8);
                let want_slot = if words.len() > 2 { w(2) } else { 0xff };
                let (gen, slot) = if want_slot < 2 {
                    let g = match self.boot.read_slot(&mut *self.disk, want_slot as u8) {
                        Some((g, _, ok)) if ok => g,
                        _ => { reply[0] = 1u64 << 63 | E_NOENT as u64; return 1; }
                    };
                    (g, want_slot as u8)
                } else {
                    match self.boot.current(&mut *self.disk) {
                        Some(v) => v,
                        None => { reply[0] = 1u64 << 63 | E_NOENT as u64; return 1; }
                    }
                };
                let (_, len, ok) = match self.boot.read_slot(&mut *self.disk, slot) {
                    Some(v) => v,
                    None => { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                };
                if !ok { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                #[allow(unused_assignments)]
                let mut len_bytes = 1usize; // reply[1] = total len
                let avail = len.saturating_sub(off);
                let n = want.min(avail);
                if n > 0 {
                    // Read the slot payload through a temporary chunk buffer.
                    let mut tmp = [0u8; MAX_DATA_WORDS * 8];
                    match self.read_payload_chunk(slot, off, &mut tmp[..n]) {
                        Some(got) => {
                            reply[1] = len as u64;
                            reply[2] = gen;
                            let dst = unsafe {
                                core::slice::from_raw_parts_mut(reply.as_mut_ptr().add(3) as *mut u8, got)
                            };
                            dst.copy_from_slice(&tmp[..got]);
                            len_bytes = 3 + (got + 7) / 8;
                        }
                        None => { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                    }
                } else {
                    reply[1] = len as u64;
                    reply[2] = gen;
                    len_bytes = 3;
                }
                reply[0] = n as u64;
                len_bytes
            }
            OP_GEN_STAGE => {
                // words: [gen, off, total_len, slot, nwords, data...]
                let gen = w(0);
                let off = w(1) as usize;
                let total = w(2) as usize;
                let slot = w(3) as u8;
                let nwords = w(4) as usize;
                let n_raw = nwords * 8;
                if slot > 1 || total > STAGE_MAX || total == 0 || off > total || nwords == 0 {
                    reply[0] = 1u64 << 63 | E_INVAL as u64;
                    return 1;
                }
                let n = (total - off).min(n_raw);
                if off == 0 {
                    self.put_hash = gen;
                    self.put_len = slot as usize | (total << 8);
                }
                let src = unsafe {
                    core::slice::from_raw_parts(words.as_ptr().add(5) as *const u8, n)
                };
                let stage = unsafe { &mut *core::ptr::addr_of_mut!(STAGE) };
                stage[off..off + n].copy_from_slice(src);
                if off + n == total {
                    let ok = self.boot.stage(&mut *self.disk, slot, gen, &stage[..total]);
                    reply[0] = if ok { total as u64 } else { 1u64 << 63 | E_IO as u64 };
                } else {
                    reply[0] = (off + n) as u64;
                }
                1
            }
            OP_GEN_COMMIT => {
                let gen = w(0);
                let slot = w(1) as u8;
                reply[0] = if self.boot.commit(&mut *self.disk, gen, slot) { 1 } else { 1u64 << 63 | E_IO as u64 };
                1
            }
            OP_GEN_SWITCH => {
                // Activate the staged slot (words[1] = slot) as generation (words[0]),
                // atomically rewriting the current pointer. If slot is not given
                // (0xff), pick the inactive slot.
                let gen = w(0);
                let active = self.boot.current(&mut *self.disk).map(|(_, s)| s).unwrap_or(1);
                let slot_w = w(1);
                let slot = if slot_w >= 2 { active ^ 1 } else { slot_w as u8 };
                if self.boot.commit(&mut *self.disk, gen, slot) {
                    reply[0] = 1;
                    reply[1] = gen;
                    reply[2] = slot as u64;
                    3
                } else {
                    reply[0] = 1u64 << 63 | E_IO as u64;
                    1
                }
            }
            OP_GEN_ROLLBACK => {
                match self.boot.rollback(&mut *self.disk) {
                    Some(g) => {
                        let slot = self.boot.current(&mut *self.disk).map(|(_, s)| s).unwrap_or(0);
                        reply[0] = 1;
                        reply[1] = g;
                        reply[2] = slot as u64;
                        3
                    }
                    None => { reply[0] = 1u64 << 63 | E_NOENT as u64; 1 }
                }
            }
            OP_READ_BLK => {
                let blk = w(0) as usize;
                let nblk = (w(1) as usize).min(1);
                if nblk == 0 || blk >= self.disk.blocks() { reply[0] = 1u64 << 63 | E_INVAL as u64; return 1; }
                let mut b = [0u8; BLOCK];
                if !(*self.disk).read(blk, &mut b) { reply[0] = 1u64 << 63 | E_IO as u64; return 1; }
                reply[0] = BLOCK as u64;
                let dst = unsafe { core::slice::from_raw_parts_mut(reply.as_mut_ptr().add(1) as *mut u8, BLOCK) };
                dst.copy_from_slice(&b);
                1 + BLOCK / 8
            }
            OP_WRITE_BLK => {
                let blk = w(0) as usize;
                if blk >= self.disk.blocks() { reply[0] = 1u64 << 63 | E_INVAL as u64; return 1; }
                let mut b = [0u8; BLOCK];
                let src = unsafe { core::slice::from_raw_parts(words.as_ptr().add(1) as *const u8, BLOCK) };
                b.copy_from_slice(src);
                reply[0] = if (*self.disk).write(blk, &b) { BLOCK as u64 } else { 1u64 << 63 | E_IO as u64 };
                1
            }
            _ => { reply[0] = 1u64 << 63 | E_INVAL as u64; 1 }
        }
    }

    fn read_payload_chunk(&mut self, slot: u8, off: usize, out: &mut [u8]) -> Option<usize> {
        let st = self.boot.start + slot as u32 * self.boot.slot_blocks;
        let mut hdr_b = [0u8; BLOCK];
        if !(*self.disk).read(st as usize, &mut hdr_b) { return None; }
        let hdr = BootHeader::decode(&hdr_b)?;
        let total = hdr.payload_len as usize;
        if off >= total { return Some(0); }
        let n = out.len().min(total - off);
        let mut done = 0usize;
        while done < n {
            let pos = off + done;
            let blk = st + 1 + (pos / BLOCK) as u32;
            let in_blk = pos % BLOCK;
            let mut b = [0u8; BLOCK];
            if !(*self.disk).read(blk as usize, &mut b) { return None; }
            let m = (n - done).min(BLOCK - in_blk);
            out[done..done + m].copy_from_slice(&b[in_blk..in_blk + m]);
            done += m;
        }
        Some(n)
    }
}

#[allow(dead_code)]
fn offset_end(off: usize, n: usize) -> usize { off + n }

#[cfg(test)]
mod tests;
