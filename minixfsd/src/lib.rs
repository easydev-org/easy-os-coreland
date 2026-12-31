//! fs-minix — read/write Minix v1 filesystem backend (`Lower`).
//!
//! On-disk format (validated against util-linux `mkfs.minix -1` / `fsck.minix`):
//!   block 0 = boot, block 1 = superblock (1 KiB blocks),
//!   block 2.. = inode bitmap, zone bitmap, inode table (32-byte inodes),
//!   then data zones.
//!   Superblock (little-endian, offsets in the 1 KiB block):
//!     u16 ninodes@0, u16 nzones@2, u16 imap_blocks@4, u16 zmap_blocks@6,
//!     u16 firstdatazone@8, u16 log_zone_size@10, u32 max_size@12,
//!     u16 magic@16 (0x138F -> 30-char dir entries, 0x137F -> 14-char)
//!   Inode (32 B): u16 mode@0, u16 uid@2, u32 size@4, u32 mtime@8,
//!     u8 gid@12, u8 nlinks@13, u16 zone[9]@14 (0..6 direct, 7 indirect,
//!     8 double indirect)
//!   Directory entry: u16 inode + name (NUL padded to 30 or 14 bytes).
//!   Bitmaps: bit set = free; zone Z bit = Z - (firstdata - 1), inode N bit = N.

#![no_std]
#![allow(unsafe_code)]

pub mod service;

#[cfg(test)]
extern crate std;

use easy_svc::errno;
use easy_svc::fs::{Lower, KIND_DIR, KIND_FILE, KIND_SYMLINK, PATH_MAX};

pub const BS: usize = 1024;
pub const INO_SIZE: usize = 32;
pub const MAGIC_30: u16 = 0x138F;
pub const MAGIC_14: u16 = 0x137F;

/// 1 KiB block device backing a Minix filesystem.
pub trait BlockDev {
    fn read_block(&mut self, blk: u32, out: &mut [u8; BS]) -> bool;
    fn write_block(&mut self, blk: u32, data: &[u8; BS]) -> bool;
}

#[derive(Clone, Copy)]
struct Sb {
    ninodes: usize,
    nzones: usize,
    imap_blk: usize,
    zmap_blk: usize,
    firstdata: usize,
    inode_tbl_blk: usize,
    dir_entry: usize, // 32 or 16
    name_len: usize,  // 30 or 14
}

pub struct MinixFs<D: BlockDev> {
    pub dev: D,
    sb: Sb,
}

fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }
fn wr16(b: &mut [u8], o: usize, v: u16) { b[o..o + 2].copy_from_slice(&v.to_le_bytes()); }
fn wr32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }

const EMPTY: [u8; BS] = [0u8; BS];

/// Whole-file scratch buffer shared by write_at/truncate. Protected by a spin
/// lock so parallel host tests (and any future multi-threaded use) cannot
/// race; on bare metal the server is single-threaded and the lock is free.
const FILE_BUF: usize = 512 * 1024;
static mut SCRATCH: [u8; FILE_BUF] = [0; FILE_BUF];
static SCRATCH_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
struct ScratchGuard;
impl ScratchGuard {
    fn acquire() -> Self {
        while SCRATCH_LOCK.compare_exchange(false, true, core::sync::atomic::Ordering::Acquire,
            core::sync::atomic::Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
        ScratchGuard
    }
    fn buf(&mut self) -> &mut [u8; FILE_BUF] { unsafe { &mut *core::ptr::addr_of_mut!(SCRATCH) } }
}
impl Drop for ScratchGuard {
    fn drop(&mut self) {
        SCRATCH_LOCK.store(false, core::sync::atomic::Ordering::Release);
    }
}

impl<D: BlockDev> MinixFs<D> {
    /// Format a blank device as a fresh Minix v1 filesystem (64 inodes,
    /// 30-char directory entries, 1 KiB blocks): superblock, bitmaps, inode
    /// table and an empty root directory with "." and "..". Used for a
    /// writable data disk that has never been formatted (P3.11); returns the
    /// opened filesystem.
    pub fn format(mut dev: D, total_blocks: usize) -> Option<MinixFs<D>> {
        if total_blocks < 16 { return None; }
        let ninodes: u16 = 64;
        let inode_tbl_blocks = (ninodes as usize * INO_SIZE + BS - 1) / BS;
        let imap_blocks: u16 = 1;
        let zmap_blocks: u16 = 1;
        let firstdata: u16 = (2 + imap_blocks as usize + zmap_blocks as usize + inode_tbl_blocks) as u16;
        // The zone bitmap is one block (8192 bits), so at most 8192 data
        // zones (!) can be addressed; cap nzones accordingly.
        let max_zones = firstdata as usize + 8190;
        let nzones: u16 = total_blocks.min(u16::MAX as usize).min(max_zones) as u16;
        if (firstdata as usize) >= total_blocks { return None; }
        let zero = EMPTY;
        // Clear block 0 (boot) and the metadata blocks.
        for b in 0..(firstdata as usize) {
            if !dev.write_block(b as u32, &zero) { return None; }
        }
        // Superblock (block 1).
        let mut sb = EMPTY;
        wr16(&mut sb, 0, ninodes);
        wr16(&mut sb, 2, nzones);
        wr16(&mut sb, 4, imap_blocks);
        wr16(&mut sb, 6, zmap_blocks);
        wr16(&mut sb, 8, firstdata);
        wr16(&mut sb, 10, 0);
        wr32(&mut sb, 12, 0x1008_1D00);
        wr16(&mut sb, 16, MAGIC_30);
        if !dev.write_block(1, &sb) { return None; }
        // Bitmaps: bit SET = allocated (matches util-linux mkfs.minix -1 and
        // the host test images: inodes 1,2,3 used => imap[0]=0b1110; zones
        // firstdata.. used => zmap bit (z - firstdata + 1)). Inode 1 (root)
        // and its directory zone (firstdata) are allocated; everything else
        // is free (bit clear).
        let mut imap = EMPTY;
        imap[1 / 8] |= 1 << (1 % 8);
        if !dev.write_block(2, &imap) { return None; }
        let mut zmap = EMPTY;
        let rbit = firstdata as usize - (firstdata as usize - 1);
        zmap[rbit / 8] |= 1 << (rbit % 8);
        if !dev.write_block(3, &zmap) { return None; }
        // Inode 1: directory, 2 entries (".", ".."), one data zone.
        let ino_blk = 2 + imap_blocks as usize + zmap_blocks as usize;
        let mut itbl = EMPTY;
        wr16(&mut itbl, 0, 0o040755);
        wr32(&mut itbl, 4, 2 * 32);
        itbl[13] = 2;
        wr16(&mut itbl, 14, firstdata);
        if !dev.write_block(ino_blk as u32, &itbl) { return None; }
        // Root directory block: "." -> 1, ".." -> 1.
        let mut dir = EMPTY;
        wr16(&mut dir, 0, 1);
        dir[2] = b'.';
        wr16(&mut dir, 32, 1);
        dir[34] = b'.'; dir[35] = b'.';
        if !dev.write_block(firstdata as u32, &dir) { return None; }
        MinixFs::new(dev)
    }

    pub fn new(mut dev: D) -> Option<MinixFs<D>> {
        let mut sb = EMPTY;
        if !dev.read_block(1, &mut sb) { return None; }
        let magic = rd16(&sb, 16);
        if magic != MAGIC_30 && magic != MAGIC_14 { return None; }
        let ninodes = rd16(&sb, 0) as usize;
        let nzones = rd16(&sb, 2) as usize;
        let imap_blk = rd16(&sb, 4) as usize;
        let zmap_blk = rd16(&sb, 6) as usize;
        let firstdata = rd16(&sb, 8) as usize;
        if ninodes == 0 || nzones == 0 || firstdata == 0 || firstdata > nzones
            || imap_blk == 0 || zmap_blk == 0 { return None; }
        let inode_tbl_blk = 2 + imap_blk + zmap_blk;
        let (dir_entry, name_len) = if magic == MAGIC_30 { (32, 30) } else { (16, 14) };
        Some(MinixFs {
            dev,
            sb: Sb { ninodes, nzones, imap_blk, zmap_blk, firstdata, inode_tbl_blk, dir_entry, name_len },
        })
    }

    pub fn geometry(&self) -> (usize, usize) { (self.sb.ninodes, self.sb.nzones) }

    fn inode_off(&self, ino: usize) -> (u32, usize) {
        let byte = self.sb.inode_tbl_blk * BS + (ino - 1) * INO_SIZE;
        ((byte / BS) as u32, byte % BS)
    }
    fn read_inode(&mut self, ino: usize) -> Option<[u8; INO_SIZE]> {
        if ino == 0 || ino >= self.sb.ninodes + 1 { return None; }
        let (blk, off) = self.inode_off(ino);
        let mut b = EMPTY;
        if !self.dev.read_block(blk, &mut b) { return None; }
        let mut out = [0u8; INO_SIZE];
        out.copy_from_slice(&b[off..off + INO_SIZE]);
        Some(out)
    }
    fn write_inode(&mut self, ino: usize, ib: &[u8; INO_SIZE]) -> bool {
        let (blk, off) = self.inode_off(ino);
        let mut b = EMPTY;
        if !self.dev.read_block(blk, &mut b) { return false; }
        b[off..off + INO_SIZE].copy_from_slice(ib);
        self.dev.write_block(blk, &b)
    }

    fn ino_mode(&self, ib: &[u8; INO_SIZE]) -> u16 { rd16(ib, 0) }
    fn ino_size(&self, ib: &[u8; INO_SIZE]) -> usize { rd32(ib, 4) as usize }
    fn ino_kind(&self, ib: &[u8; INO_SIZE]) -> u8 {
        match self.ino_mode(ib) & 0o170000 {
            0o040000 => KIND_DIR,
            0o120000 => KIND_SYMLINK,
            _ => KIND_FILE,
        }
    }
    fn ino_zone(&self, ib: &[u8; INO_SIZE], i: usize) -> u16 { rd16(ib, 14 + i * 2) }

    fn block_of(&mut self, z: u16) -> [u8; BS] {
        let mut b = EMPTY;
        if z != 0 { let _ = self.dev.read_block(z as u32, &mut b); }
        b
    }
    fn write_block(&mut self, z: u16, b: &[u8; BS]) -> bool {
        self.dev.write_block(z as u32, b)
    }

    fn bitmap_read(&mut self, blk: usize) -> [u8; BS] {
        let mut b = EMPTY;
        let _ = self.dev.read_block(blk as u32, &mut b);
        b
    }
    fn bitmap_write(&mut self, blk: usize, b: &[u8; BS]) -> bool {
        self.dev.write_block(blk as u32, b)
    }
    fn zbit(&self, z: usize) -> usize { z - (self.sb.firstdata - 1) }
    /// Block number of the inode bitmap (always block 2).
    fn imap_block(&self) -> usize { 2 }
    /// Block number of the zone bitmap (right after the inode bitmap).
    fn zmap_block(&self) -> usize { 2 + self.sb.imap_blk }
    fn alloc_zone(&mut self) -> u16 {
        let first = self.sb.firstdata;
        let nz = self.sb.nzones;
        let bm_blk = self.zmap_block();
        let mut bm = self.bitmap_read(bm_blk);
        for z in first..nz {
            let bit = self.zbit(z);
            if bit < self.sb.zmap_blk * BS * 8 && bm[bit / 8] & (1 << (bit % 8)) == 0 {
                bm[bit / 8] |= 1 << (bit % 8);
                if self.bitmap_write(bm_blk, &bm) { return z as u16; }
                return 0;
            }
        }
        0
    }
    fn free_zone(&mut self, z: u16) {
        if (z as usize) < self.sb.firstdata { return; }
        let bit = self.zbit(z as usize);
        if bit / 8 >= BS { return; }
        let bm_blk = self.zmap_block();
        let mut bm = self.bitmap_read(bm_blk);
        bm[bit / 8] &= !(1 << (bit % 8));
        let _ = self.bitmap_write(bm_blk, &bm);
    }
    fn alloc_inode(&mut self) -> usize {
        let ni = self.sb.ninodes;
        let bm_blk = self.imap_block();
        let mut bm = self.bitmap_read(bm_blk);
        for n in 1..ni {
            if n < self.sb.imap_blk * BS * 8 && bm[n / 8] & (1 << (n % 8)) == 0 {
                bm[n / 8] |= 1 << (n % 8);
                if self.bitmap_write(bm_blk, &bm) { return n; }
                return 0;
            }
        }
        0
    }
    fn free_inode(&mut self, n: usize) {
        if n == 0 || n >= self.sb.ninodes { return; }
        let bm_blk = self.imap_block();
        let mut bm = self.bitmap_read(bm_blk);
        bm[n / 8] &= !(1 << (n % 8));
        let _ = self.bitmap_write(bm_blk, &bm);
    }

    fn free_file_zones(&mut self, ib: &mut [u8; INO_SIZE]) {
        for i in 0..7 {
            let z = self.ino_zone(ib, i);
            if z != 0 { self.free_zone(z); wr16(ib, 14 + i * 2, 0); }
        }
        let iz = self.ino_zone(ib, 7);
        if iz != 0 {
            let ind = self.block_of(iz);
            for k in 0..(BS / 2) {
                let z = rd16(&ind, k * 2);
                if z != 0 { self.free_zone(z); }
            }
            self.free_zone(iz);
            wr16(ib, 14 + 7 * 2, 0);
        }
        let dz = self.ino_zone(ib, 8);
        if dz != 0 {
            let dind = self.block_of(dz);
            for k in 0..(BS / 2) {
                let z = rd16(&dind, k * 2);
                if z != 0 {
                    let ind = self.block_of(z);
                    for j in 0..(BS / 2) {
                        let z2 = rd16(&ind, j * 2);
                        if z2 != 0 { self.free_zone(z2); }
                    }
                    self.free_zone(z);
                }
            }
            self.free_zone(dz);
            wr16(ib, 14 + 8 * 2, 0);
        }
    }

    /// Read up to `out.len()` bytes at file offset `off` from inode `ino`
    /// (works for directories too).
    fn read_inode_at_raw(&mut self, ino: usize, off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        let size = self.ino_size(&ib);
        if off >= size || out.is_empty() { return Ok(0); }
        let want = core::cmp::min(out.len(), size - off);
        let single = BS / 2;
        let mut produced = 0usize;
        // map each block index to a zone
        let mut i = off / BS;
        let end_blk = (off + want + BS - 1) / BS;
        while i < end_blk && produced < want {
            let z = if i < 7 {
                self.ino_zone(&ib, i) as usize
            } else if i < 7 + single {
                let iz = self.ino_zone(&ib, 7);
                if iz == 0 { 0 } else {
                    let ind = self.block_of(iz);
                    rd16(&ind, (i - 7) * 2) as usize
                }
            } else {
                let rel = i - 7 - single;
                let slot = rel / single;
                let e = rel % single;
                let dz = self.ino_zone(&ib, 8);
                if dz == 0 || slot >= single { 0 } else {
                    let dind = self.block_of(dz);
                    let iz = rd16(&dind, slot * 2);
                    if iz == 0 { 0 } else {
                        let ind = self.block_of(iz);
                        rd16(&ind, e * 2) as usize
                    }
                }
            };
            let blk_start = i * BS;
            let within = if off > blk_start { off - blk_start } else { 0 };
            let n = core::cmp::min(BS - within, want - produced);
            if z != 0 {
                let b = self.block_of(z as u16);
                out[produced..produced + n].copy_from_slice(&b[within..within + n]);
            } else {
                for k in 0..n { out[produced + k] = 0; }
            }
            produced += n;
            i += 1;
        }
        Ok(produced)
    }

    /// Read from a regular file inode; directories are rejected with EISDIR.
    fn read_inode_at(&mut self, ino: usize, off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_kind(&ib) == KIND_DIR { return Err(errno::EISDIR); }
        self.read_inode_at_raw(ino, off, out)
    }

    /// Rewrite inode `ino`'s entire content to `data`; returns bytes written or
    /// None when out of zones.
    fn write_file(&mut self, ino: usize, data: &[u8]) -> Option<usize> {
        let mut ib = self.read_inode(ino)?;
        self.free_file_zones(&mut ib);
        let nblocks = (data.len() + BS - 1) / BS;
        let single = BS / 2;
        let cap = 7 + single + single * single;
        if nblocks > cap { return None; }
        let mut ind1 = EMPTY;
        let mut ind1_zone = 0u16;
        let mut dind = EMPTY;
        let mut dind_zone = 0u16;
        let mut ind2 = EMPTY;
        let mut ind2_zone = 0u16;
        let mut cur_slot: i32 = -1;
        let mut ok = true;
        for i in 0..nblocks {
            let z = self.alloc_zone();
            if z == 0 { ok = false; break; }
            let mut buf = EMPTY;
            let lo = i * BS;
            let hi = core::cmp::min(lo + BS, data.len());
            buf[..hi - lo].copy_from_slice(&data[lo..hi]);
            if !self.write_block(z, &buf) { ok = false; break; }
            if i < 7 {
                wr16(&mut ib, 14 + i * 2, z);
            } else if i < 7 + single {
                if ind1_zone == 0 {
                    ind1_zone = self.alloc_zone();
                    if ind1_zone == 0 { ok = false; break; }
                    wr16(&mut ib, 14 + 7 * 2, ind1_zone);
                }
                wr16(&mut ind1, (i - 7) * 2, z);
            } else {
                if dind_zone == 0 {
                    dind_zone = self.alloc_zone();
                    if dind_zone == 0 { ok = false; break; }
                    wr16(&mut ib, 14 + 8 * 2, dind_zone);
                }
                let rel = i - 7 - single;
                let slot = rel / single;
                let e = rel % single;
                if slot as i32 != cur_slot {
                    if ind2_zone != 0 { let _ = self.write_block(ind2_zone, &ind2); }
                    ind2 = EMPTY;
                    ind2_zone = self.alloc_zone();
                    if ind2_zone == 0 { ok = false; break; }
                    cur_slot = slot as i32;
                    wr16(&mut dind, slot * 2, ind2_zone);
                }
                wr16(&mut ind2, e * 2, z);
            }
        }
        if ind1_zone != 0 { let _ = self.write_block(ind1_zone, &ind1); }
        if ind2_zone != 0 { let _ = self.write_block(ind2_zone, &ind2); }
        if dind_zone != 0 { let _ = self.write_block(dind_zone, &dind); }
        if !ok { return None; }
        wr32(&mut ib, 4, data.len() as u32);
        self.write_inode(ino, &ib);
        Some(data.len())
    }

    fn dir_find(&mut self, dir_ino: usize, name: &[u8]) -> Option<usize> {
        let ib = self.read_inode(dir_ino)?;
        if self.ino_kind(&ib) != KIND_DIR { return None; }
        let size = self.ino_size(&ib);
        let de = self.sb.dir_entry;
        let nl = self.sb.name_len;
        let mut off = 0usize;
        while off + de <= size {
            let mut b = EMPTY;
            let _ = self.read_inode_at_raw(dir_ino, off, &mut b[..de]);
            let ino = rd16(&b, 0) as usize;
            let nm = &b[2..2 + nl];
            let l = nm.iter().position(|&c| c == 0).unwrap_or(nl);
            if ino != 0 && &nm[..l] == name { return Some(ino); }
            off += de;
        }
        None
    }

    fn lookup(&mut self, canon: &[u8]) -> Result<usize, u32> {
        let mut cur = 1usize;
        for comp in canon.split(|&c| c == b'/') {
            if comp.is_empty() { continue; }
            if comp.len() > self.sb.name_len { return Err(errno::ENOENT); }
            match self.dir_find(cur, comp) {
                Some(c) => cur = c,
                None => return Err(errno::ENOENT),
            }
        }
        Ok(cur)
    }

    fn lookup_parent(&mut self, canon: &[u8]) -> Result<(usize, usize, usize), u32> {
        let name_off = match canon.iter().rposition(|&c| c == b'/') {
            Some(i) => i + 1,
            None => 0,
        };
        let name = &canon[name_off..];
        if name.is_empty() { return Err(errno::EINVAL); }
        let parent_path = &canon[..name_off.saturating_sub(1).max(0)];
        let parent = if name_off <= 1 { 1 } else { self.lookup(parent_path)? };
        Ok((parent, name_off, name.len()))
    }

    fn dir_add(&mut self, dir_ino: usize, name: &[u8], child: usize) -> Result<(), u32> {
        if name.len() > self.sb.name_len { return Err(errno::ENAMETOOLONG); }
        let ib = self.read_inode(dir_ino).ok_or(errno::EIO)?;
        let size = self.ino_size(&ib);
        let de = self.sb.dir_entry;
        let nl = self.sb.name_len;
        // reuse a free slot
        let mut off = 0usize;
        while off + de <= size {
            let mut b = EMPTY;
            let _ = self.read_inode_at_raw(dir_ino, off, &mut b[..de]);
            if rd16(&b, 0) == 0 {
                wr16(&mut b, 0, child as u16);
                for k in 0..nl { b[2 + k] = if k < name.len() { name[k] } else { 0 }; }
                return self.write_at_internal(dir_ino, off, &b[..de], false);
            }
            off += de;
        }
        // append new entry
        let mut ent = EMPTY;
        wr16(&mut ent, 0, child as u16);
        for k in 0..nl { ent[2 + k] = if k < name.len() { name[k] } else { 0 }; }
        self.write_at_internal(dir_ino, size, &ent[..de], true)
    }

    fn dir_remove(&mut self, dir_ino: usize, name: &[u8]) -> Result<(), u32> {
        let ib = self.read_inode(dir_ino).ok_or(errno::EIO)?;
        let size = self.ino_size(&ib);
        let de = self.sb.dir_entry;
        let nl = self.sb.name_len;
        let mut off = 0usize;
        while off + de <= size {
            let mut b = EMPTY;
            let _ = self.read_inode_at_raw(dir_ino, off, &mut b[..de]);
            let ino = rd16(&b, 0) as usize;
            let nm = &b[2..2 + nl];
            let l = nm.iter().position(|&c| c == 0).unwrap_or(nl);
            if ino != 0 && &nm[..l] == name {
                for k in 0..de { b[k] = 0; }
                return self.write_at_internal(dir_ino, off, &b[..de], false);
            }
            off += de;
        }
        Err(errno::ENOENT)
    }

    /// Write `data` at offset `off` into inode `ino`. Because the whole-file
    /// writer is used, existing content is read first into a static buffer
    /// (files up to FILE_BUF bytes). `append_only` allows writing past EOF
    /// (directory growth).
    fn write_at_internal(&mut self, ino: usize, off: usize, data: &[u8], append_only: bool) -> Result<(), u32> {
        let mut guard = ScratchGuard::acquire();
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        let old_size = self.ino_size(&ib);
        let new_size = if append_only { old_size + data.len() } else { core::cmp::max(old_size, off + data.len()) };
        if new_size > FILE_BUF { return Err(errno::EFBIG); }
        let buf = guard.buf();
        // read existing content
        if old_size > 0 {
            self.read_inode_at_raw(ino, 0, &mut buf[..old_size])?;
        }
        buf[off..off + data.len()].copy_from_slice(data);
        self.write_file(ino, &buf[..new_size]).ok_or(errno::ENOSPC)?;
        Ok(())
    }

    fn unlink_inode(&mut self, ino: usize, is_dir: bool) {
        let mut ib = match self.read_inode(ino) { Some(i) => i, None => return };
        let links = ib[13] as i16;
        if !is_dir && links > 1 {
            ib[13] = (links - 1) as u8;
            self.write_inode(ino, &ib);
            return;
        }
        self.free_file_zones(&mut ib);
        self.free_inode(ino);
        for b in ib.iter_mut() { *b = 0; }
        self.write_inode(ino, &ib);
    }
}

impl<D: BlockDev> Lower for MinixFs<D> {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let ino = self.lookup(path)?;
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_mode(&ib) == 0 { return Err(errno::ENOENT); }
        Ok((self.ino_kind(&ib), self.ino_size(&ib) as u64))
    }

    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let ino = self.lookup(path)?;
        self.read_inode_at(ino, off, out)
    }

    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let ino = self.lookup(path)?;
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_kind(&ib) != KIND_SYMLINK { return Err(errno::EINVAL); }
        self.read_inode_at(ino, 0, out)
    }

    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let ino = self.lookup(path)?;
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_kind(&ib) != KIND_DIR { return Err(errno::ENOTDIR); }
        let size = self.ino_size(&ib);
        let de = self.sb.dir_entry;
        let nl = self.sb.name_len;
        let mut off = 0usize;
        let mut w = 0usize;
        while off + de <= size {
            let mut b = EMPTY;
            let _ = self.read_inode_at_raw(ino, off, &mut b[..de]);
            let child = rd16(&b, 0) as usize;
            off += de;
            if child == 0 { continue; }
            let nm = &b[2..2 + nl];
            let l = nm.iter().position(|&c| c == 0).unwrap_or(nl);
            if l == 0 || (l == 1 && nm[0] == b'.') || (l == 2 && &nm[..2] == b"..") { continue; }
            let ce = match self.read_inode(child) { Some(c) => c, None => continue };
            if self.ino_mode(&ce) == 0 { continue; }
            if w + 2 + l > out.len() { break; }
            out[w] = self.ino_kind(&ce);
            out[w + 1] = l as u8;
            out[w + 2..w + 2 + l].copy_from_slice(&nm[..l]);
            w += 2 + l;
        }
        Ok(w)
    }

    fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
        if path == b"/" { return Err(errno::EISDIR); }
        let ino = match self.lookup(path) {
            Ok(i) => i,
            Err(errno::ENOENT) => {
                let parent = self.lookup_parent(path)?;
                let nino = self.alloc_inode();
                if nino == 0 { return Err(errno::ENOSPC); }
                let mut ib = [0u8; INO_SIZE];
                wr16(&mut ib, 0, 0o100644);
                ib[13] = 1;
                if !self.write_inode(nino, &ib) { self.free_inode(nino); return Err(errno::EIO); }
                let name = &path[parent.1..parent.1 + parent.2];
                if let Err(e) = self.dir_add(parent.0, name, nino) {
                    self.unlink_inode(nino, false);
                    return Err(e);
                }
                // bump parent link count not needed for files
                nino
            }
            Err(e) => return Err(e),
        };
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_kind(&ib) == KIND_DIR { return Err(errno::EISDIR); }
        self.write_at_internal(ino, off, data, false)?;
        Ok(data.len())
    }

    fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
        let ino = self.lookup(path)?;
        let mut guard = ScratchGuard::acquire();
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        if self.ino_kind(&ib) == KIND_DIR { return Err(errno::EISDIR); }
        let old = self.ino_size(&ib);
        let new = core::cmp::min(old, len);
        let buf = guard.buf();
        if new > 0 { self.read_inode_at_raw(ino, 0, &mut buf[..new])?; }
        self.write_file(ino, &buf[..new]).ok_or(errno::ENOSPC)?;
        if len > old {
            // grow with zeros
            let grow = core::cmp::min(len, FILE_BUF);
            for k in old..grow { buf[k] = 0; }
            self.write_file(ino, &buf[..grow]).ok_or(errno::ENOSPC)?;
        }
        Ok(())
    }

    fn chmod(&mut self, path: &[u8], mode: u16) -> Result<(), u32> {
        let ino = self.lookup(path)?;
        let mut ib = self.read_inode(ino).ok_or(errno::EIO)?;
        let cur = self.ino_mode(&ib);
        // preserve the file-type bits, replace the permission bits
        wr16(&mut ib, 0, (cur & 0o170000) | (mode & 0o7777));
        if !self.write_inode(ino, &ib) { return Err(errno::EIO); }
        Ok(())
    }

    fn mkdir(&mut self, path: &[u8]) -> Result<(), u32> {
        if path == b"/" || self.lookup(path).is_ok() { return Err(errno::EEXIST); }
        let (parent, noff, nlen) = self.lookup_parent(path)?;
        let pib = self.read_inode(parent).ok_or(errno::EIO)?;
        if self.ino_kind(&pib) != KIND_DIR { return Err(errno::ENOTDIR); }
        let name = &path[noff..noff + nlen];
        if name.len() > self.sb.name_len { return Err(errno::ENAMETOOLONG); }
        let nino = self.alloc_inode();
        if nino == 0 { return Err(errno::ENOSPC); }
        let mut ib = [0u8; INO_SIZE];
        wr16(&mut ib, 0, 0o040755);
        ib[13] = 2;
        if !self.write_inode(nino, &ib) { self.free_inode(nino); return Err(errno::EIO); }
        // "." and ".." entries
        if let Err(e) = self.dir_add(nino, b".", nino).and_then(|_| self.dir_add(nino, b"..", parent)) {
            self.unlink_inode(nino, true);
            return Err(e);
        }
        if let Err(e) = self.dir_add(parent, name, nino) {
            self.unlink_inode(nino, true);
            return Err(e);
        }
        // adding a directory bumps the parent's link count (".." of the child)
        if let Some(mut pib) = self.read_inode(parent) {
            pib[13] = pib[13].saturating_add(1);
            self.write_inode(parent, &pib);
        }
        Ok(())
    }

    fn unlink(&mut self, path: &[u8]) -> Result<(), u32> {
        if path == b"/" { return Err(errno::EBUSY); }
        let ino = self.lookup(path)?;
        let ib = self.read_inode(ino).ok_or(errno::EIO)?;
        let is_dir = self.ino_kind(&ib) == KIND_DIR;
        if is_dir {
            // only empty dirs (just . and ..)
            let mut names = [0u8; 128];
            let n = self.readdir(path, &mut names)?;
            let mut o = 0;
            while o < n {
                let l = names[o + 1] as usize;
                let nm = &names[o + 2..o + 2 + l];
                if nm != b"." && nm != b".." { return Err(errno::ENOTEMPTY); }
                o += 2 + l;
            }
        }
        let (parent, noff, nlen) = self.lookup_parent(path)?;
        self.dir_remove(parent, &path[noff..noff + nlen])?;
        self.unlink_inode(ino, is_dir);
        if is_dir {
            if let Some(mut pib) = self.read_inode(parent) {
                pib[13] = pib[13].saturating_sub(1);
                self.write_inode(parent, &pib);
            }
        }
        Ok(())
    }

    fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), u32> {
        let ino = self.lookup(from)?;
        let (fp, fo, fl) = self.lookup_parent(from)?;
        // if destination exists, remove it first (files only)
        if let Ok(di) = self.lookup(to) {
            let dib = self.read_inode(di).ok_or(errno::EIO)?;
            if self.ino_kind(&dib) == KIND_DIR { return Err(errno::EISDIR); }
            let (dp, dno, dnl) = self.lookup_parent(to)?;
            self.dir_remove(dp, &to[dno..dno + dnl])?;
            self.unlink_inode(di, false);
        }
        let (tp, tno, tnl) = self.lookup_parent(to)?;
        let tib = self.read_inode(tp).ok_or(errno::EIO)?;
        if self.ino_kind(&tib) != KIND_DIR { return Err(errno::ENOTDIR); }
        self.dir_add(tp, &to[tno..tno + tnl], ino)?;
        self.dir_remove(fp, &from[fo..fo + fl])?;
        Ok(())
    }
}

const _: usize = PATH_MAX;

#[cfg(test)]
mod tests_host;
