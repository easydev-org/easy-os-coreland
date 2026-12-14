//! minixfs_rs — read/write Minix v1 filesystem server (ring 3, no_std).
//!
//! On-disk (validated against util-linux `mkfs.minix -1` / `fsck.minix`):
//!   block 0 = boot, block 1 = superblock, block 2 = inode bitmap,
//!   block 3 = zone bitmap, blocks 4.. = inode table (32-byte inodes),
//!   then data zones (zone = 1 KiB). Superblock (little-endian):
//!     u16 ninodes, u16 nzones, u16 imap_blocks, u16 zmap_blocks,
//!     u16 firstdatazone, u16 log_zone_size, u32 max_size, u16 magic(0x138F)
//!   Inode (32B): u16 mode, u16 uid, u32 size, u32 mtime, u8 gid, u8 nlinks,
//!     u16 zone[9]  (0..6 direct, 7 = 1st indirect, 8 = 2nd indirect)
//!   Directory entry (16B): u16 inode, char name[14]
//!   Zone bitmap bits are inverted (0 = used) per mkfs convention; inode bitmap
//!   0 = used as well (both bitmaps: bit set = free). We honor that.
//!
//! IPC (same shape as easyfs/sqfs, ep50 req / ep51 reply, SharedPage#0 data page):
//!   -1 stop, -2 ls, -3 mount, -10 PATH_OPEN, -11 READ_CHUNK, -12 OPEN(create/trunc),
//!   -13 WRITE_CHUNK, -14 MKDIR, -15 READDIR, -16 UNLINK, -17 STAT.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const REQ_EP: u64 = 50;
const REP_EP: u64 = 51;
const DRV_REQ: u64 = 60;
const DRV_REP: u64 = 61;

const P_PATH: usize = 1024;
const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_FLAGS: usize = 1296;
const P_DATA: usize = 512;
const P_WDATA: usize = 1536;

const BS: usize = 1024;
const MAGIC: u16 = 0x138F;
const INO_SIZE: usize = 32;
// Minix v1 with 30-char names (magic 0x138F): a directory entry is a 2-byte
// inode number followed by a 30-byte NUL-padded name, i.e. 32 bytes total.
// (The 14-char variant, magic 0x137F, uses 16-byte entries.) We target 0x138F
// to match util-linux mkfs.minix -1 defaults and stay fsck-clean.
const DIR_ENTRY: usize = 32;
const NAME_LEN: usize = 30;
const MAX_INODES: usize = 256;

const UP: u64 = 0x7F01;
const BAD: u64 = 0x7FAD;

fn drv_read(sector: u64, slot: u64) -> u64 { e::send(DRV_REQ, sector * 8 + slot); e::recv(DRV_REP) }
fn drv_write(sector: u64, slot: u64) -> u64 {
    e::send(DRV_REQ, (-(((sector * 8 + slot) as i64) + 2)) as u64);
    e::recv(DRV_REP)
}

static mut PG: usize = 0;
/// The shared data page as a byte slice (4 KiB frame mapped at PG).
#[inline]
fn page() -> &'static mut [u8] {
    // SAFETY: PG is the 4 KiB shared frame mapped once at startup; this server is
    // single-threaded and its sole user, so access is exclusive.
    unsafe { core::slice::from_raw_parts_mut(PG as *mut u8, 4096) }
}
#[inline] fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o+1]]) }
#[inline] fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3]]) }
#[inline] fn wr16(b: &mut [u8], o: usize, v: u16) { b[o..o+2].copy_from_slice(&v.to_le_bytes()); }
#[inline] fn wr32(b: &mut [u8], o: usize, v: u32) { b[o..o+4].copy_from_slice(&v.to_le_bytes()); }

/// Read `n` bytes at byte offset `off` into dst (via blk, using the shared page
/// as staging). Works only for small n (metadata); returns bool.
fn read_bytes(off: u64, dst: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < dst.len() {
        let abs = off + done as u64;
        let sec = abs / 512;
        let within = (abs % 512) as usize;
        if drv_read(sec, 0) != 0 { return false; }
        let p = page();
        let n = core::cmp::min(512 - within, dst.len() - done);
        for k in 0..n { dst[done + k] = p[within + k]; }
        done += n;
    }
    true
}
fn write_bytes_at(off: u64, src: &[u8]) -> bool {
    let mut done = 0usize;
    while done < src.len() {
        let abs = off + done as u64;
        let sec = abs / 512;
        let within = (abs % 512) as usize;
        // read-modify-write the sector
        if drv_read(sec, 0) != 0 { return false; }
        let n = core::cmp::min(512 - within, src.len() - done);
        {
            let p = page();
            for k in 0..n { p[within + k] = src[done + k]; }
        }
        if drv_write(sec, 0) != 0 { return false; }
        done += n;
    }
    true
}

struct Sb {
    ninodes: usize, nzones: usize, imap_blk: usize, zmap_blk: usize,
    firstdata: usize, inode_tbl_blk: usize,
}
struct Fs { sb: Sb }

impl Fs {
    fn load() -> Option<Fs> {
        // superblock at block 1 (byte 1024)
        let mut sb = [0u8; 18];
        if !read_bytes(1024, &mut sb) { return None; }
        if rd16(&sb, 16) != MAGIC { return None; }
        let ninodes = rd16(&sb, 0) as usize;
        let nzones = rd16(&sb, 2) as usize;
        let imap = rd16(&sb, 4) as usize;
        let zmap = rd16(&sb, 6) as usize;
        let firstdata = rd16(&sb, 8) as usize;
        let inode_tbl_blk = 2 + imap + zmap;
        let fs = Fs { sb: Sb { ninodes, nzones, imap_blk: imap, zmap_blk: zmap, firstdata, inode_tbl_blk } };
        fs.rebuild_inode_bitmap();
        fs.rebuild_zone_bitmap();
        Some(fs)
    }

    /// Re-derive the inode bitmap from the inode table (bit set iff inode mode
    /// field != 0). mkfs.minix can pre-set bits for reserved-but-empty inodes;
    /// once real files exist fsck flags those, so we normalize from the modes.
    fn rebuild_inode_bitmap(&self) {
        let mut bm = [0u8; BS];
        for n in 1..self.sb.ninodes {
            let mut ib = [0u8; INO_SIZE];
            if self.read_inode(n, &mut ib) && rd16(&ib, 0) != 0 {
                let bit = self.ibit(n);
                bm[bit/8] |= 1 << (bit%8);
            }
        }
        let _ = write_bytes_at(self.inode_bitmap_block() * BS as u64, &bm);
    }

    /// Re-derive the zone-usage bitmap from the inode table and write it back.
    /// mkfs.minix v1 does not reliably mark some referenced data zones (e.g. the
    /// root directory's zone) as used in the zmap, so a fresh alloc would reuse a
    /// live zone and corrupt the fs. This scan (like fsck) marks every zone that
    /// any inode references — direct, single- and double-indirect blocks — as used.
    fn rebuild_zone_bitmap(&self) {
        let mut bm = [0u8; BS];
        if !read_bytes(self.zone_bitmap_block() * BS as u64, &mut bm) { return; }
        // Clear all data-zone bits first (we recompute them). The zmap uses the
        // fsck.minix v1 convention: physical zone Z <-> bit (Z - (firstdata - 1)),
        // so clear via zbit(Z) (NOT the absolute zone number).
        for z in self.sb.firstdata..self.sb.nzones {
            let bit = self.zbit(z);
            if bit/8 < bm.len() { bm[bit/8] &= !(1 << (bit%8)); }
        }
        let nzones = self.sb.nzones;
        let mark = |bm: &mut [u8], z: usize| {
            if z >= self.sb.firstdata && z < nzones {
                let bit = self.zbit(z);
                bm[bit/8] |= 1 << (bit%8);
            }
        };
        for ino in 1..=self.sb.ninodes {
            let mut ib = [0u8; INO_SIZE];
            if !self.read_inode(ino, &mut ib) { continue; }
            if rd16(&ib, 0) == 0 { continue; } // unused inode
            for i in 0..7 {
                let z = self.ino_zone(&ib, i) as usize;
                mark(&mut bm, z);
            }
            let iz = self.ino_zone(&ib, 7) as usize;
            if iz != 0 {
                mark(&mut bm, iz);
                let mut ind = [0u8; BS];
                if read_bytes(iz as u64 * BS as u64, &mut ind) {
                    for k in 0..(BS/2) { mark(&mut bm, rd16(&ind, k*2) as usize); }
                }
            }
            let dz = self.ino_zone(&ib, 8) as usize;
            if dz != 0 {
                mark(&mut bm, dz);
                // double indirect: one level of indirect blocks
                let mut ind = [0u8; BS];
                if read_bytes(dz as u64 * BS as u64, &mut ind) {
                    for k in 0..(BS/2) {
                        let z = rd16(&ind, k*2) as usize;
                        if z != 0 {
                            mark(&mut bm, z);
                            let mut ind2 = [0u8; BS];
                            if read_bytes(z as u64 * BS as u64, &mut ind2) {
                                for j in 0..(BS/2) { mark(&mut bm, rd16(&ind2, j*2) as usize); }
                            }
                        }
                    }
                }
            }
        }
        let _ = write_bytes_at(self.zone_bitmap_block() * BS as u64, &bm);
    }

    fn inode_off(&self, ino: usize) -> u64 { (self.sb.inode_tbl_blk * BS + (ino - 1) * INO_SIZE) as u64 }

    fn read_inode(&self, ino: usize, out: &mut [u8; INO_SIZE]) -> bool {
        if ino == 0 || ino > self.sb.ninodes { return false; }
        read_bytes(self.inode_off(ino), out)
    }
    fn write_inode(&self, ino: usize, ino_buf: &[u8; INO_SIZE]) -> bool {
        write_bytes_at(self.inode_off(ino), ino_buf)
    }

    fn ino_mode(&self, ino_buf: &[u8; INO_SIZE]) -> u16 { rd16(ino_buf, 0) }
    fn ino_size(&self, ino_buf: &[u8; INO_SIZE]) -> usize { rd32(ino_buf, 4) as usize }
    fn ino_is_dir(&self, ino_buf: &[u8; INO_SIZE]) -> bool { rd16(ino_buf, 0) & 0o170000 == 0o040000 }
    fn ino_zone(&self, ino_buf: &[u8; INO_SIZE], i: usize) -> u16 { rd16(ino_buf, 14 + i * 2) }

    /// Adjust inode `n`'s link count by `delta` and persist the inode.
    fn bump_nlinks(&self, n: usize, delta: i8) {
        let mut ib = [0u8; INO_SIZE];
        if !self.read_inode(n, &mut ib) { return; }
        let cur = ib[13] as i16;
        let nv = (cur + delta as i16).max(0);
        ib[13] = nv as u8;
        self.write_inode(n, &ib);
    }

    /// Drop one link to inode `n`. When the count reaches zero, free every zone
    /// it references and its inode bit, then zero the on-disk record so fsck sees
    /// an unused inode.
    fn unlink_inode(&self, n: usize) {
        let mut ib = [0u8; INO_SIZE];
        if !self.read_inode(n, &mut ib) { return; }
        let cur = ib[13] as i16;
        if cur > 1 {
            ib[13] = (cur - 1) as u8;
            self.write_inode(n, &ib);
            return;
        }
        // Last link: free zones + bitmap bit, then clear the inode.
        self.free_file_zones(&mut ib);
        self.free_inode(n);
        for b in ib.iter_mut() { *b = 0; }
        self.write_inode(n, &ib);
    }


    /// Read a file's full bytes (up to `cap`) into out; returns length.
    fn read_file(&self, ino_buf: &[u8; INO_SIZE], out: &mut [u8], cap: usize) -> usize {
        let size = core::cmp::min(self.ino_size(ino_buf), cap);
        let mut produced = 0usize;
        // direct zones 0..6
        for i in 0..7 {
            if produced >= size { break; }
            let z = self.ino_zone(ino_buf, i) as u64;
            if z == 0 { produced += core::cmp::min(BS, size - produced); continue; } // sparse/hole
            let n = core::cmp::min(BS, size - produced);
            if !read_bytes(z * BS as u64, &mut out[produced..produced + n]) { break; }
            produced += n;
        }
        // 1st indirect (zone 7)
        if produced < size {
            let iz = self.ino_zone(ino_buf, 7) as u64;
            if iz != 0 {
                let mut ind = [0u8; BS];
                read_bytes(iz * BS as u64, &mut ind);
                let mut k = 0;
                while k < BS / 2 && produced < size {
                    let z = rd16(&ind, k * 2) as u64;
                    let n = core::cmp::min(BS, size - produced);
                    if z != 0 { read_bytes(z * BS as u64, &mut out[produced..produced + n]); }
                    produced += n; k += 1;
                }
            }
        }
        produced
    }

    /// Resolve an absolute path to an inode number, walking directories.
    fn lookup(&self, path: &[u8]) -> Option<usize> {
        let mut comps = SplitPath::new(path);
        let mut cur = 1usize; // root
        let mut ibuf = [0u8; INO_SIZE];
        while let Some(name) = comps.next() {
            if name.is_empty() { continue; }
            if !self.read_inode(cur, &mut ibuf) || !self.ino_is_dir(&ibuf) { return None; }
            match self.dir_find(&ibuf, name) {
                Some(child) => cur = child,
                None => return None,
            }
        }
        Some(cur)
    }

    // ---- write support ----
    fn zone_bitmap_block(&self) -> u64 { (2 + self.sb.imap_blk) as u64 }   // zmap at blk 2+imap
    fn inode_bitmap_block(&self) -> u64 { 2u64 }                            // imap at blk 2

    // Bitmap bit indices (verified empirically against fsck.minix v1):
    //   zone Z  -> zmap bit (Z - (firstdata - 1))
    //   inode N -> imap bit N
    #[inline]
    fn zbit(&self, z: usize) -> usize { z - (self.sb.firstdata - 1) }
    #[inline]
    fn ibit(&self, n: usize) -> usize { n }

    /// Allocate a free data zone (mark used in zmap). Returns zone number or 0.
    fn alloc_zone(&self) -> u16 {
        let mut bm = [0u8; BS];
        if !read_bytes(self.zone_bitmap_block() * BS as u64, &mut bm) { return 0; }
        // 1 = used, 0 = free. Only data zones (>= firstdata) are allocatable.
        for z in self.sb.firstdata..self.sb.nzones {
            let bit = self.zbit(z);
            if bm[bit/8] & (1 << (bit%8)) == 0 {
                bm[bit/8] |= 1 << (bit%8);
                if write_bytes_at(self.zone_bitmap_block() * BS as u64, &bm) { return z as u16; }
                return 0;
            }
        }
        0
    }

    /// Free data zone `z` (clear its bit).
    fn free_zone(&self, z: u16) {
        if (z as usize) < self.sb.firstdata { return; }
        let mut bm = [0u8; BS];
        if !read_bytes(self.zone_bitmap_block() * BS as u64, &mut bm) { return; }
        let bit = self.zbit(z as usize);
        bm[bit/8] &= !(1 << (bit%8));
        let _ = write_bytes_at(self.zone_bitmap_block() * BS as u64, &bm);
    }

    /// Allocate a free inode (mark used in imap). Returns inode number or 0.
    fn alloc_inode(&self) -> usize {
        let mut bm = [0u8; BS];
        if !read_bytes(self.inode_bitmap_block() * BS as u64, &mut bm) { return 0; }
        // inode N uses imap bit N; bit 0 is reserved (inode 0 invalid).
        for n in 1..self.sb.ninodes {
            let bit = self.ibit(n);
            if bm[bit/8] & (1 << (bit%8)) == 0 {
                bm[bit/8] |= 1 << (bit%8);
                if write_bytes_at(self.inode_bitmap_block() * BS as u64, &bm) { return n; }
                return 0;
            }
        }
        0
    }

    /// Free inode `n`'s bitmap bit.
    fn free_inode(&self, n: usize) {
        if n == 0 || n >= self.sb.ninodes { return; }
        let mut bm = [0u8; BS];
        if !read_bytes(self.inode_bitmap_block() * BS as u64, &mut bm) { return; }
        let bit = self.ibit(n);
        bm[bit/8] &= !(1 << (bit%8));
        let _ = write_bytes_at(self.inode_bitmap_block() * BS as u64, &bm);
    }

    /// Free every data zone referenced by an inode (direct + single indirect),
    /// and the indirect block itself. Clears the inode's zone pointers.
    fn free_file_zones(&self, ib: &mut [u8; INO_SIZE]) {
        for i in 0..7 {
            let z = self.ino_zone(ib, i);
            if z != 0 { self.free_zone(z); }
            wr16(ib, 14 + i*2, 0);
        }
        let iz = self.ino_zone(ib, 7);
        if iz != 0 {
            let mut ind = [0u8; BS];
            if read_bytes(iz as u64 * BS as u64, &mut ind) {
                for k in 0..(BS/2) {
                    let z = rd16(&ind, k*2);
                    if z != 0 { self.free_zone(z); }
                }
            }
            self.free_zone(iz);
            wr16(ib, 14 + 7*2, 0);
        }
        let dz = self.ino_zone(ib, 8);
        if dz != 0 { self.free_zone(dz); wr16(ib, 14 + 8*2, 0); }
    }

    /// Rewrite file `ino`'s body to exactly `data` (0..=size). Frees old zones
    /// first (no leak), supports up to 7 direct + 256 single-indirect blocks.
    /// Returns bytes written, or 0 on error.
    fn write_file(&self, ino: usize, data: &[u8]) -> usize {
        let mut ib = [0u8; INO_SIZE];
        if !self.read_inode(ino, &mut ib) { return 0; }
        self.free_file_zones(&mut ib);

        let nblocks = (data.len() + BS - 1) / BS;
        let capacity = 7 + BS / 2; // direct + single-indirect slots
        if nblocks > capacity { return 0; } // caller must keep files within this model

        let mut ind = [0u8; BS];
        let mut ind_zone: u16 = 0;
        let mut ok = true;
        for i in 0..nblocks {
            let z = self.alloc_zone();
            if z == 0 { ok = false; break; }
            let mut buf = [0u8; BS];
            let lo = i * BS;
            let hi = core::cmp::min(lo + BS, data.len());
            buf[..hi-lo].copy_from_slice(&data[lo..hi]);
            if !write_bytes_at(z as u64 * BS as u64, &buf) { ok = false; break; }
            if i < 7 {
                wr16(&mut ib, 14 + i*2, z);
            } else {
                if ind_zone == 0 {
                    ind_zone = self.alloc_zone();
                    if ind_zone == 0 { ok = false; break; }
                    wr16(&mut ib, 14 + 7*2, ind_zone);
                }
                wr16(&mut ind, (i - 7) * 2, z);
            }
        }
        if ind_zone != 0 {
            let _ = write_bytes_at(ind_zone as u64 * BS as u64, &ind);
        }
        if !ok { return 0; }
        wr32(&mut ib, 4, data.len() as u32);
        self.write_inode(ino, &ib);
        data.len()
    }

    /// Insert a directory entry (name -> child ino) into dir inode.
    fn dir_add(&self, dir_ino: usize, name: &[u8], child: usize) -> bool {
        let mut ib = [0u8; INO_SIZE];
        if !self.read_inode(dir_ino, &mut ib) { return false; }
        let entries = (self.ino_size(&ib) / DIR_ENTRY).max(2); // include . and ..
        // find the zone holding the last slot; we scan zones for a free (ino==0) slot
        let size = self.ino_size(&ib);
        let mut z_idx = 0usize;
        let mut scratch = [0u8; BS];
        // Walk existing entries looking for a zero slot within allocated size.
        let mut slot_off = 0usize;
        while slot_off < size {
            let z = self.ino_zone(&ib, slot_off / BS) as u64;
            if z == 0 { slot_off += BS; continue; }
            if !read_bytes(z * BS as u64, &mut scratch) { return false; }
            let p = slot_off % BS;
            let mut q = p;
            while q + DIR_ENTRY <= BS && slot_off + (q - p) < size {
                let ino = rd16(&scratch, q) as usize;
                if ino == 0 {
                    wr16(&mut scratch, q, child as u16);
                    for k in 0..NAME_LEN { scratch[q+2+k] = if k < name.len() { name[k] } else { 0 }; }
                    return write_bytes_at(z * BS as u64, &scratch);
                }
                q += DIR_ENTRY;
            }
            slot_off += BS;
        }
        // No free slot within current size: append a new 16-byte entry, growing file.
        let mut newfile = [0u8; 65536];
        let nfcap = newfile.len();
        let flen = self.read_file(&ib, &mut newfile, nfcap);
        let mut nb = [0u8; NAME_LEN];
        for k in 0..core::cmp::min(name.len(), NAME_LEN) { nb[k] = name[k]; }
        let mut ent = [0u8; DIR_ENTRY];
        wr16(&mut ent, 0, child as u16);
        ent[2..2+NAME_LEN].copy_from_slice(&nb);
        newfile[flen..flen+DIR_ENTRY].copy_from_slice(&ent);
        // rewrite dir file with new size (allocates fresh zones; old leaked, fine for demo)
        let written = self.write_file(dir_ino, &newfile[..flen+DIR_ENTRY]);
        let mut ib2 = [0u8; INO_SIZE];
        self.read_inode(dir_ino, &mut ib2);
        wr32(&mut ib2, 4, (flen+DIR_ENTRY) as u32);
        self.write_inode(dir_ino, &ib2);
        written >= flen+DIR_ENTRY
    }

    fn dir_remove(&self, dir_ino: usize, name: &[u8]) -> bool {
        let mut ib = [0u8; INO_SIZE];
        if !self.read_inode(dir_ino, &mut ib) { return false; }
        let size = self.ino_size(&ib);
        let mut slot_off = 0usize;
        let mut scratch = [0u8; BS];
        while slot_off < size {
            let z = self.ino_zone(&ib, slot_off / BS) as u64;
            if z == 0 { slot_off += BS; continue; }
            if !read_bytes(z * BS as u64, &mut scratch) { return false; }
            let p = slot_off % BS;
            let mut q = p;
            while q + DIR_ENTRY <= BS && slot_off + (q - p) < size {
                let ino = rd16(&scratch, q) as usize;
                let nm = &scratch[q+2..q+2+NAME_LEN];
                let mut nl = 0; while nl < NAME_LEN && nm[nl] != 0 { nl += 1; }
                if ino != 0 && &nm[..nl] == name {
                    wr16(&mut scratch, q, 0); // zero = free
                    for k in 0..NAME_LEN { scratch[q+2+k] = 0; }
                    return write_bytes_at(z * BS as u64, &scratch);
                }
                q += DIR_ENTRY;
            }
            slot_off += BS;
        }
        false
    }

    /// Find the parent dir inode + final name for a path (for create).
    fn lookup_parent(&self, path: &[u8]) -> Option<(usize, usize, usize)> {
        // returns (parent_ino, name_start, name_len) in `path`
        let mut last_slash = None;
        for i in (0..path.len()).rev() { if path[i] == b'/' { last_slash = Some(i); break; } }
        let (parent_path, name) = match last_slash {
            Some(i) => (&path[..i], &path[i+1..]),
            None => (&path[..0], path),
        };
        if name.is_empty() { return None; }
        let parent = if parent_path.is_empty() { 1 } else { self.lookup(parent_path)? };
        // find name offset in original path
        let name_off = path.len() - name.len();
        Some((parent, name_off, name.len()))
    }

    fn dir_find(&self, dir_ino: &[u8; INO_SIZE], name: &[u8]) -> Option<usize> {
        let size = self.ino_size(dir_ino);
        let mut scratch = [0u8; BS];
        let mut off = 0usize;
        while off < size {
            let z = self.ino_zone(dir_ino, off / BS) as u64;
            if z == 0 { off += BS; continue; }
            if !read_bytes(z * BS as u64, &mut scratch) { return None; }
            let mut p = 0usize;
            while p + DIR_ENTRY <= BS && off + p < size {
                let ino = rd16(&scratch, p) as usize;
                let nm = &scratch[p + 2..p + 2 + NAME_LEN];
                let mut nl = 0; while nl < NAME_LEN && nm[nl] != 0 { nl += 1; }
                if ino != 0 && &nm[..nl] == name { return Some(ino); }
                p += DIR_ENTRY;
            }
            off += BS;
        }
        None
    }
}

struct SplitPath<'a> { s: &'a [u8], i: usize }
impl<'a> SplitPath<'a> { fn new(s: &'a [u8]) -> Self { SplitPath { s, i: 0 } } }
impl<'a> Iterator for SplitPath<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        while self.i < self.s.len() && self.s[self.i] == b'/' { self.i += 1; }
        if self.i >= self.s.len() { return None; }
        let st = self.i;
        while self.i < self.s.len() && self.s[self.i] != b'/' { self.i += 1; }
        Some(&self.s[st..self.i])
    }
}

fn read_path() -> &'static [u8] {
    let p = page();
    let mut n = 0usize;
    while n < 255 && p[P_PATH + n] != 0 { n += 1; }
    e::slice_at(p.as_ptr() as usize + P_PATH, n)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let page_va = match e::map_shared(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
    // SAFETY: single-task static written once at startup.
    unsafe { PG = page_va; }
    let fs = match Fs::load() { Some(f) => f, None => { e::log(BAD); e::exit(1); } };

    // 64 KiB whole-file scratch lives in .bss, not the (small) user stack.
    let whole = unsafe { &mut *core::ptr::addr_of_mut!(WHOLE) };
    let mut ibuf = [0u8; INO_SIZE];

    loop {
        let req = e::recv(REQ_EP) as i64;
        if req == -1 { break; }
        match req {
            -20 => { // READ_INTO (dataspace): whole file decoded into a shared buffer.
                // The client passed a SharedBuffer cap (size at fs::P_BUFLEN) and the
                // path at fs::P_PATH. We read the file straight into that buffer and
                // reply with the byte count — no per-chunk IPC.
                let want = e::rd_u64(page(), e::fs::P_BUFLEN) as usize;
                if want == 0 { e::send(REP_EP, 0); continue; }
                // Snapshot the path before we re-map the page as the buffer.
                let mut pbuf = [0u8; 256];
                let pl = e::rd_cstr(page(), e::fs::P_PATH).len().min(255);
                pbuf[..pl].copy_from_slice(&e::rd_cstr(page(), e::fs::P_PATH)[..pl]);
                let ino = match fs.lookup(&pbuf[..pl]) {
                    Some(i) => i,
                    None => { e::send(REP_EP, 0); continue; }
                };
                if !fs.read_inode(ino, &mut ibuf) || fs.ino_is_dir(&ibuf) {
                    e::send(REP_EP, 0); continue;
                }
                let mut copy = [0u8; INO_SIZE];
                copy.copy_from_slice(&ibuf);
                let cap = core::cmp::min(want, fs.ino_size(&copy));
                let got = match e::recv_buffer(want) {
                    Some(mut buf) => fs.read_file(&copy, buf.as_mut_slice(), cap),
                    None => { e::send(REP_EP, 0); continue; }
                };
                e::send(REP_EP, got as u64);
            }
            -3 => { // mount
                let nm = b"minix";
                for (i, &b) in nm.iter().enumerate() { { let __p = page(); __p[i] = b; } }
                { let __p = page(); let __l = nm.len(); __p[__l] = 0; }
                e::send(REP_EP, 1);
            }
            -10 => { // PATH_OPEN
                let path = read_path();
                match fs.lookup(path) {
                    Some(ino) => {
                        if !fs.read_inode(ino, &mut ibuf) { e::send(REP_EP, 0); continue; }
                        let isdir = fs.ino_is_dir(&ibuf);
                        if isdir { e::send(REP_EP, 1u64 << 63); }
                        else {
                            // Report the TRUE inode size (the dataspace READ_INTO path
                            // re-reads into the client buffer independently), so files
                            // larger than the legacy 64 KiB chunk cache are not truncated.
                            let sz = fs.ino_size(&ibuf) as u64;
                            let cap = whole.len();
                            let n = fs.read_file(&ibuf, &mut whole[..], cap);
                            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                            unsafe { CACHE_LEN = n; CACHE_VALID = 1; }
                            e::send(REP_EP, (sz << 16) | 1);
                        }
                    }
                    None => e::send(REP_EP, 0),
                }
            }
            -11 => { // READ_CHUNK (P_CHUNK is a BYTE offset, protocol v2)
                let off = e::rd_u32(page(), P_CHUNK) as usize;
                // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                let n = unsafe { if CACHE_VALID != 0 { CACHE_LEN } else { 0 } };
                if off >= n { e::send(REP_EP, 0); continue; }
                // Return up to the rest of the page (issue #5): was 512 B/call.
                let cnt = core::cmp::min(4096 - P_DATA, n - off);
                {
                    let __p = page();
                    for k in 0..cnt { __p[P_DATA + k] = whole[off + k]; }
                }
                e::send(REP_EP, cnt as u64);
            }
            -17 => { // STAT
                let path = read_path();
                match fs.lookup(path) {
                    Some(ino) => {
                        if !fs.read_inode(ino, &mut ibuf) { e::send(REP_EP, 0); continue; }
                        let isdir = fs.ino_is_dir(&ibuf);
                        let sz = fs.ino_size(&ibuf) as u64;
                        for k in 0..8 { { let __p = page(); __p[k] = ((sz >> (8*k)) & 0xff) as u8; } }
                        { let __p = page(); __p[8] = if isdir {1} else {2}; }
                        e::send(REP_EP, (1u64 << 63) | (sz & 0x7fff_ffff_ffff));
                    }
                    None => e::send(REP_EP, 0),
                }
            }
            -12 => { // OPEN (create if flags bit0, trunc bit1) -> (len<<16)|tok(ino)
                let path = read_path();
                let flags = e::rd_u32(page(), P_FLAGS) as u64;
                let ino = match fs.lookup(path) {
                    Some(ino) => {
                        if flags & 2 != 0 { let _ = fs.write_file(ino, &[]); }
                        ino
                    }
                    None => {
                        if flags & 1 == 0 { e::send(REP_EP, 0); continue; }
                        // create: allocate inode, zero it, insert dir entry
                        let nino = fs.alloc_inode();
                        if nino == 0 { e::send(REP_EP, 0); continue; }
                        let mut ib = [0u8; INO_SIZE];
                        wr16(&mut ib, 0, 0o100644); wr32(&mut ib, 4, 0);
                        ib[14..14+18].copy_from_slice(&[0u8;18]);
                        fs.write_inode(nino, &ib);
                        if let Some((parent, noff, nlen)) = fs.lookup_parent(path) {
                            let name = &path[noff..noff+nlen];
                            fs.dir_add(parent, name, nino);
                        }
                        nino
                    }
                };
                let mut ib = [0u8; INO_SIZE]; fs.read_inode(ino, &mut ib);
                let sz = fs.ino_size(&ib) as u64;
                e::send(REP_EP, (sz << 16) | (ino as u64 & 0xffff));
            }
            -13 => { // WRITE_CHUNK: tok@1280(ino), chunk@1288, data@1536, 512B
                let ino = e::rd_u32(page(), P_TOKEN) as usize;
                let chunk = e::rd_u32(page(), P_CHUNK) as usize;
                if ino == 0 { e::send(REP_EP, 0); continue; }
                // load existing file, splice chunk, rewrite (simple whole-file model)
                let cur = unsafe { &mut *core::ptr::addr_of_mut!(WHOLE) };
                let mut ib = [0u8; INO_SIZE]; fs.read_inode(ino, &mut ib);
                let ccap = cur.len();
                let curlen = fs.read_file(&ib, &mut cur[..], ccap);
                let off = chunk * 512;
                if off + 512 > cur.len() { e::send(REP_EP, 0); continue; }
                for k in 0..512 { cur[off+k] = page()[P_WDATA + k]; }
                let newlen = core::cmp::max(curlen, off + 512);
                let w = fs.write_file(ino, &cur[..newlen]);
                e::send(REP_EP, if w >= newlen { 512 } else { 0 });
            }
            -14 => { // MKDIR
                let path = read_path();
                if fs.lookup(path).is_some() { e::send(REP_EP, 1); continue; } // exists
                let nino = fs.alloc_inode();
                if nino == 0 { e::send(REP_EP, 0); continue; }
                let mut ib = [0u8; INO_SIZE];
                wr16(&mut ib, 0, 0o040755); wr32(&mut ib, 4, (2*DIR_ENTRY) as u32);
                wr16(&mut ib, 0+26, 2); // nlinks at offset 22? recompute below
                // nlinks u8 at offset 22? layout: mode0 uid2 size4 mtime8 gid12 nlinks13
                ib[13] = 2;
                fs.write_inode(nino, &ib);
                // dir body: . and ..
                let mut body = [0u8; 2*DIR_ENTRY];
                wr16(&mut body, 0, nino as u16); body[2] = b'.';
                let parent = fs.lookup_parent(path).map(|(p,_,_)| p).unwrap_or(1);
                wr16(&mut body, DIR_ENTRY, parent as u16); body[DIR_ENTRY+2]=b'.'; body[DIR_ENTRY+3]=b'.';
                fs.write_file(nino, &body);
                if let Some((p, noff, nlen)) = fs.lookup_parent(path) {
                    fs.dir_add(p, &path[noff..noff+nlen], nino);
                    fs.bump_nlinks(p, 1); // the child's '..' adds a link to parent
                }
                e::send(REP_EP, 1);
            }
            -16 => { // UNLINK
                let path = read_path();
                if let Some((parent, noff, nlen)) = fs.lookup_parent(path) {
                    // Resolve the child before removing the dir entry.
                    let child = fs.lookup(path);
                    let ok = fs.dir_remove(parent, &path[noff..noff+nlen]);
                    if ok {
                        if let Some(c) = child {
                            let mut cb = [0u8; INO_SIZE];
                            let is_dir = fs.read_inode(c, &mut cb) && fs.ino_is_dir(&cb);
                            fs.unlink_inode(c);
                            if is_dir { fs.bump_nlinks(parent, -1); } // drop the child's '..'
                        }
                    }
                    e::send(REP_EP, if ok {1} else {0});
                } else { e::send(REP_EP, 0); }
            }
            _ => { e::send(REP_EP, 0); }
        }
        let _ = &fs;
    }
    e::exit(0);
}

static mut WHOLE: [u8; 65536] = [0u8; 65536];
static mut CACHE_LEN: usize = 0;
static mut CACHE_VALID: u8 = 0;
