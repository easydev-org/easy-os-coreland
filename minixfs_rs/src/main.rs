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

use easyrt as e;

// Endpoints by cap order (no numeric ids). bootinit grants minixfs, in order:
//   EP#0=fs_req, EP#1=fs_rep, EP#2=blk_req, EP#3=blk_rep.
use core::sync::atomic::AtomicU64;
static REQ_EP: AtomicU64 = AtomicU64::new(0);
static REP_EP: AtomicU64 = AtomicU64::new(0);
static DRV_REQ: AtomicU64 = AtomicU64::new(0);
static DRV_REP: AtomicU64 = AtomicU64::new(0);
#[inline] fn req_ep() -> u64 { REQ_EP.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn rep_ep() -> u64 { REP_EP.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn drv_req() -> u64 { DRV_REQ.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn drv_rep() -> u64 { DRV_REP.load(core::sync::atomic::Ordering::Relaxed) }

const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_FLAGS: usize = 1296;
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

// Single-sector block I/O (for any small one-off access).
#[allow(dead_code)]
fn drv_read(sector: u64, slot: u64) -> u64 { e::send(drv_req(), sector * 8 + slot); e::recv(drv_rep()) }
#[allow(dead_code)]
fn drv_write(sector: u64, slot: u64) -> u64 {
    e::send(drv_req(), (-(((sector * 8 + slot) as i64) + 2)) as u64);
    e::recv(drv_rep())
}

// Bulk block I/O: move up to 8 sectors (4 KiB, one data page) per IPC round-trip.
// BULK_RD / BULK_WR tags mirror the driver's 0xBB / 0xAA word layouts:
//   bits 0..15 = nsec, 16..19 = slot, 24..55 = start sector.
const BULK_RD: u64 = 0xBB00_0000_0000_0000;
const BULK_WR: u64 = 0xAA00_0000_0000_0000;
fn bulk(sector: u64, nsec: u64, slot: u64, write: bool) -> bool {
    let tag = if write { BULK_WR } else { BULK_RD };
    let w = tag | (nsec & 0xFFFF) | ((slot & 0xF) << 16) | (((sector & 0xFFFF_FFFF)) << 24);
    e::send(drv_req(), w);
    let rep = e::recv(drv_rep());
    if rep == u64::MAX { return false; }
    let got = rep >> 32;
    (rep & 0xFFFF_FFFF) == 0 && got == nsec
}

static mut PG: usize = 0;
static mut PG_LEN: usize = 0;
const DMA_REGION_BYTES: usize = 256 * 1024;
/// The shared data page as a byte slice (4 KiB frame mapped at PG).
#[inline]
fn page() -> &'static mut [u8] {
    // SAFETY: PG is the whole blk-data DMA region (256 KiB) mapped once at startup.
    unsafe { core::slice::from_raw_parts_mut(PG as *mut u8, PG_LEN) }
}
#[inline] fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o+1]]) }
#[inline] fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3]]) }
#[inline] fn wr16(b: &mut [u8], o: usize, v: u16) { b[o..o+2].copy_from_slice(&v.to_le_bytes()); }
#[inline] fn wr32(b: &mut [u8], o: usize, v: u32) { b[o..o+4].copy_from_slice(&v.to_le_bytes()); }

/// Read `n` bytes at byte offset `off` into dst via bulk multi-sector reads
/// (<= 8 sectors = 4 KiB per blk IPC round-trip), the same proven pattern sqfs uses.
fn read_bytes(off: u64, dst: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < dst.len() {
        let abs = off + done as u64;
        let sec0 = abs / 512;
        let within = (abs % 512) as usize;
        let remaining = dst.len() - done;
        let need_bytes = within + remaining;
        let max_nsec = (unsafe { PG_LEN } / 512).max(1) as u64;
        let nsec = core::cmp::min(((need_bytes + 511) / 512) as u64, max_nsec);
        if !bulk(sec0, nsec, 0, false) { return false; }
        let avail = nsec as usize * 512;
        if within >= avail { return false; }
        let n = core::cmp::min(avail - within, remaining);
        let p = page();
        for k in 0..n { dst[done + k] = p[within + k]; }
        done += n;
    }
    true
}
/// Write `n` bytes at byte offset `off` via bulk multi-sector writes. A partial
/// (unaligned / short) run is read-modify-written; a run that exactly covers whole
/// sectors from the page start is written directly.
fn write_bytes_at(off: u64, src: &[u8]) -> bool {
    // Per-sector read-modify-write using an INDEPENDENT local sector buffer, then
    // a single bulk-write of that sector. (Using page() as both the DMA landing
    // buffer and the edit buffer proved fragile: the edit was lost.)
    let mut done = 0usize;
    while done < src.len() {
        let abs = off + done as u64;
        let sec = abs / 512;
        let within = (abs % 512) as usize;
        let n = core::cmp::min(512 - within, src.len() - done);
        // Read the current sector into a private buffer.
        let mut buf = [0u8; 512];
        if !bulk(sec, 1, 0, false) { return false; }
        { let p = page(); for k in 0..512 { buf[k] = p[k]; } }
        // Splice in the caller's bytes.
        for k in 0..n { buf[within + k] = src[done + k]; }
        // Stage the whole sector into the shared DMA page and bulk-write it.
        { let p = page(); for k in 0..512 { p[k] = buf[k]; } }
        if !bulk(sec, 1, 0, true) { return false; }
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
    fn load_into(dst: &mut Fs) -> bool {
        // superblock at block 1 (byte 1024)
        let mut sb = [0u8; 18];
        if !read_bytes(1024, &mut sb) { return false; }
        if rd16(&sb, 16) != MAGIC { return false; }
        let ninodes = rd16(&sb, 0) as usize;
        let nzones = rd16(&sb, 2) as usize;
        let imap = rd16(&sb, 4) as usize;
        let zmap = rd16(&sb, 6) as usize;
        let firstdata = rd16(&sb, 8) as usize;
        let inode_tbl_blk = 2 + imap + zmap;
        *dst = Fs { sb: Sb { ninodes, nzones, imap_blk: imap, zmap_blk: zmap, firstdata, inode_tbl_blk } };
        let fs = &*dst;

        fs.rebuild_inode_bitmap();
        fs.rebuild_zone_bitmap();
        true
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
            let n = core::cmp::min(BS, size - produced);
            if z != 0 { read_bytes(z * BS as u64, &mut out[produced..produced + n]); }
            produced += n;
        }
        // single indirect (zone 7): up to BS/2 data zones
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
        // double indirect (zone 8): BS/2 * BS/2 data zones
        if produced < size {
            let dz = self.ino_zone(ino_buf, 8) as u64;
            if dz != 0 {
                let mut dind = [0u8; BS];
                read_bytes(dz * BS as u64, &mut dind);
                let mut a = 0;
                while a < BS / 2 && produced < size {
                    let iz = rd16(&dind, a * 2) as u64;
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
                    a += 1;
                }
            }
        }
        produced
    }

    /// Resolve an absolute path to an inode number, walking directories.
    fn lookup(&self, path: &[u8]) -> Option<usize> {
        self.lookup_from(1, path)
    }

    /// Resolve `path` relative to `root` (per-session root inode). `..` is
    /// rejected: a session cannot traverse out of its root subtree.
    fn lookup_from(&self, root: usize, path: &[u8]) -> Option<usize> {
        let mut comps = SplitPath::new(path);
        let mut cur = root;
        let mut ibuf = [0u8; INO_SIZE];
        while let Some(name) = comps.next() {
            if name.is_empty() || name == b"." { continue; }
            if name == b".." { return None; }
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

    /// Load both bitmaps from disk into the resident cache (call once at mount).


    /// Flush dirty bitmaps back to disk (one bulk write each).


    /// Allocate a free data zone (mark used in zmap). Returns zone number or 0.
    fn alloc_zone(&self) -> u16 {
        // Snapshot the geometry into STACK locals before any I/O: the bulk write's
        // send/recv was observed to corrupt the .bss Fs fields (firstdata read back
        // as 0 after I/O), which made the returned zone compute as 0 -> writes to
        // zone 0 = superblock. Locals live on the stack and are immune.
        let firstdata = self.sb.firstdata;
        let nzones = self.sb.nzones;
        let zmap_blk = self.zone_bitmap_block();
        let mut bm = [0u8; BS];
        if !read_bytes(zmap_blk * BS as u64, &mut bm) { return 0; }
        for z in firstdata..nzones {
            let bit = z - (firstdata - 1);
            if bm[bit/8] & (1 << (bit%8)) == 0 {
                bm[bit/8] |= 1 << (bit%8);
                if write_bytes_at(zmap_blk * BS as u64, &bm) {
                    return z as u16; // `z` is a stack local -> survives I/O
                }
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
        // 7 direct + (BS/2) single-indirect + (BS/2)*(BS/2) double-indirect.
        let single = BS / 2;
        let capacity = 7 + single + single * single;
        if nblocks > capacity { return 0; }

        let mut ind1 = [0u8; BS];      // single-indirect block
        let mut ind1_zone: u16 = 0;
        let mut dind = [0u8; BS];      // double-indirect block
        let mut dind_zone: u16 = 0;
        let mut ind2 = [0u8; BS];      // the current second-level block
        let mut ind2_zone: u16 = 0;
        let mut cur_slot: i32 = -1;    // which 2nd-level slot ind2_zone backs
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
            } else if i < 7 + single {
                if ind1_zone == 0 {
                    ind1_zone = self.alloc_zone();
                    if ind1_zone == 0 { ok = false; break; }
                    wr16(&mut ib, 14 + 7*2, ind1_zone);
                }
                wr16(&mut ind1, (i - 7) * 2, z);
            } else {
                // double indirect
                if dind_zone == 0 {
                    dind_zone = self.alloc_zone();
                    if dind_zone == 0 { ok = false; break; }
                    wr16(&mut ib, 14 + 8*2, dind_zone);
                }
                let rel = i - 7 - single;
                let slot = rel / single;      // which 2nd-level indirect block
                let off  = rel % single;      // entry within it
                if slot as i32 != cur_slot {
                    // flush the previous 2nd-level block, then allocate a new one
                    if ind2_zone != 0 {
                        let _ = write_bytes_at(ind2_zone as u64 * BS as u64, &ind2);
                    }
                    ind2 = [0u8; BS];
                    ind2_zone = self.alloc_zone();
                    if ind2_zone == 0 { ok = false; break; }
                    cur_slot = slot as i32;
                    wr16(&mut dind, slot * 2, ind2_zone);
                }
                wr16(&mut ind2, off * 2, z);
            }
        }
        if ind1_zone != 0 { let _ = write_bytes_at(ind1_zone as u64 * BS as u64, &ind1); }
        if ind2_zone != 0 { let _ = write_bytes_at(ind2_zone as u64 * BS as u64, &ind2); }
        if dind_zone != 0 { let _ = write_bytes_at(dind_zone as u64 * BS as u64, &dind); }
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
        // No free slot within current size: append a new entry, growing the file.
        // Scratch lives in .bss (a 64 KiB stack array overflowed the 128 KiB user
        // stack in-guest and zeroed the root inode).
        let newfile = unsafe { &mut *core::ptr::addr_of_mut!(DIRSCRATCH) };
        let nfcap = newfile.len();
        let flen = self.read_file(&ib, &mut newfile[..], nfcap);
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

    /// Find the parent dir inode + final name for a path (for create), relative
    /// to session `root`.
    fn lookup_parent_from(&self, root: usize, path: &[u8]) -> Option<(usize, usize, usize)> {
        // returns (parent_ino, name_start, name_len) in `path`
        let mut last_slash = None;
        for i in (0..path.len()).rev() { if path[i] == b'/' { last_slash = Some(i); break; } }
        let (parent_path, name) = match last_slash {
            Some(i) => (&path[..i], &path[i+1..]),
            None => (&path[..0], path),
        };
        if name.is_empty() || name == b".." { return None; }
        let parent = if parent_path.is_empty() { root } else { self.lookup_from(root, parent_path)? };
        // find name offset in original path
        let name_off = path.len() - name.len();
        Some((parent, name_off, name.len()))
    }
    fn lookup_parent(&self, path: &[u8]) -> Option<(usize, usize, usize)> {
        self.lookup_parent_from(1, path)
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

// The path is copied OUT of the control page into this private .bss buffer, so
// block-I/O DMA into the page (read_bytes/write_bytes_at use the whole 4 KiB page
// as the transfer window) cannot clobber it mid-lookup.
static mut PATHBUF: [u8; 256] = [0u8; 256];

// ---- per-client SESSION server (Genode File_system session) ----------------

const SESSROOT_MAX: usize = 32;
struct MinixSrv { roots: [(u64, u64); SESSROOT_MAX] }
impl MinixSrv {
    fn session_root(&self, req: &e::Request) -> usize {
        for i in 0..SESSROOT_MAX {
            if self.roots[i].0 == req.session_id && self.roots[i].0 != 0 { return self.roots[i].1 as usize; }
        }
        1
    }
    fn set_session_root(&mut self, label: u64, sid: u64, path: &[u8]) -> Result<u64, u32> {
        let fs = unsafe { &*core::ptr::addr_of!(FS_STATIC) };
        if label == 0 || e::name_hash(path) != label { return Err(e::fs::ERR_INVAL); }
        let ino = match fs.lookup(path) { Some(i) => i, None => return Err(e::fs::ERR_NOENT) };
        let mut ib = [0u8; INO_SIZE];
        if !fs.read_inode(ino, &mut ib) || !fs.ino_is_dir(&ib) { return Err(e::fs::ERR_NOTDIR); }
        let mut slot = None;
        for i in 0..SESSROOT_MAX {
            if self.roots[i].0 == 0 || self.roots[i].0 == sid { slot = Some(i); break; }
        }
        if let Some(i) = slot { self.roots[i] = (sid, ino as u64); }
        Ok(1)
    }
}
impl e::Server for MinixSrv {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let op = req.op;
        let arg = req.arg;
        if op == e::fs::SOP_SET_ROOT {
            let req_label = req.label;
            let req_sid = req.session_id;
            let r = match req.data {
                Some(b) => {
                    let mut pbuf = [0u8; 256];
                    let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                    pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                    self.set_session_root(req_label, req_sid, &pbuf[..pl])
                }
                None => Err(e::fs::ERR_INVAL),
            };
            let rep = match r { Ok(v) => e::Reply::ok(v), Err(e) => e::Reply::err(e) };
            return e::Action::Reply(rep.word());
        }
        let root_ino = self.session_root(&req);
        let buf = req.data;
        let __r: Result<u64, u32> = (|| {
        let fs = unsafe { &*core::ptr::addr_of!(FS_STATIC) };
        let mut ibuf = [0u8; INO_SIZE];
        match op {
            x if x == e::fs::SOP_SIZE => {
                match buf {
                    Some(b) => {
                        let mut pbuf = [0u8; 256];
                        let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                        pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                        match fs.lookup_from(root_ino, &pbuf[..pl]) {
                            Some(ino) => {
                                if !fs.read_inode(ino, &mut ibuf) { Err(e::fs::ERR_IO) }
                                else if fs.ino_is_dir(&ibuf) { Err(e::fs::ERR_ISDIR) }
                                else { Ok(fs.ino_size(&ibuf) as u64) }
                            }
                            None => Err(e::fs::ERR_NOENT),
                        }
                    }
                    None => Err(e::fs::ERR_INVAL),
                }
            }
            x if x == e::fs::SOP_READ => {
                match buf {
                    Some(mut b) => {
                        let mut pbuf = [0u8; 256];
                        let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                        pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                        match fs.lookup_from(root_ino, &pbuf[..pl]) {
                            None => Err(e::fs::ERR_NOENT),
                            Some(ino) => {
                                if !fs.read_inode(ino, &mut ibuf) { Err(e::fs::ERR_IO) }
                                else if fs.ino_is_dir(&ibuf) { Err(e::fs::ERR_ISDIR) }
                                else {
                                    let mut copy = [0u8; INO_SIZE]; copy.copy_from_slice(&ibuf);
                                    let hdr = e::fs::SESS_HDR;
                                    if b.len() < hdr { return Err(e::fs::ERR_INVAL); }
                                    let cap = core::cmp::min(b.len() - hdr, fs.ino_size(&copy));
                                    Ok(fs.read_file(&copy, &mut b.as_mut_slice()[hdr..], cap) as u64)
                                }
                            }
                        }
                    }
                    None => Err(e::fs::ERR_INVAL),
                }
            }
            x if x == e::fs::SOP_WRITE => {
                match buf {
                    Some(b) => {
                        let mut pbuf = [0u8; 256];
                        let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                        pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                        let path = &pbuf[..pl];
                        let dstart = e::fs::SESS_HDR;
                        let dlen = arg.saturating_sub(dstart as u32) as usize;
                        let ino = match fs.lookup_from(root_ino, path) {
                            Some(i) => i,
                            None => {
                                let nino = fs.alloc_inode();
                                if nino == 0 { return Err(e::fs::ERR_NOSPC); }
                                let mut ib = [0u8; INO_SIZE];
                                wr16(&mut ib, 0, 0o100644);
                                ib[13] = 1;
                                fs.write_inode(nino, &ib);
                                if let Some((parent, noff, nlen)) = fs.lookup_parent_from(root_ino, path) {
                                    fs.dir_add(parent, &path[noff..noff+nlen], nino);
                                }
                                nino
                            }
                        };
                        Ok(fs.write_file(ino, &b.as_slice()[dstart..dstart + dlen]) as u64)
                    }
                    None => Err(e::fs::ERR_INVAL),
                }
            }
            x if x == e::fs::SOP_STAT => {
                match buf {
                    Some(b) => {
                        let mut pbuf = [0u8; 256];
                        let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                        pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                        match fs.lookup_from(root_ino, &pbuf[..pl]) {
                            Some(ino) => {
                                if !fs.read_inode(ino, &mut ibuf) { Err(e::fs::ERR_IO) }
                                else {
                                    let isdir = fs.ino_is_dir(&ibuf);
                                    let sz = fs.ino_size(&ibuf) as u64;
                                    Ok(e::Stat { is_dir: isdir, size: sz }.to_word())
                                }
                            }
                            None => Err(e::fs::ERR_NOENT),
                        }
                    }
                    None => Err(e::fs::ERR_INVAL),
                }
            }
            x if x == e::fs::SOP_OPEN_READ => Ok(1),
            _ => Err(e::fs::ERR_INVAL),
        }
        })();
        let rep = match __r {
            Ok(v) => e::Reply::ok(v),
            Err(e) => e::Reply::err(e),
        };
        e::Action::Reply(rep.word())
    }
}

fn main() -> ! {
    e::log(UP);
    {
        use core::sync::atomic::Ordering;
        REQ_EP.store(match e::endpoint_named(manifest::endpoint::FS_REQ){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
        DRV_REQ.store(match e::endpoint_named(manifest::endpoint::FS_BLK_REQ){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
        DRV_REP.store(match e::endpoint_named(manifest::endpoint::FS_BLK_REP){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
    }
    // The block driver DMAs into a shared page we own (SharedPage#0): the DISK I/O
    // buffer, independent of per-client sessions.
    let (page_va, page_len) = match e::cap_slot_named(e::CAP_REGION, b"blk-data") {
        Some(slot) => {
            let va = match e::region_map(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
            (va, DMA_REGION_BYTES)
        }
        None => {
            let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
            let va = match e::map_shared(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
            (va, 4096)
        }
    };
    // SAFETY: single-task static written once at startup.
    unsafe { PG = page_va; PG_LEN = page_len; }
    // FS_STATIC is .bss-resident so the mount never lives on the (small) stack.
    if !Fs::load_into(unsafe { &mut *core::ptr::addr_of_mut!(FS_STATIC) }) { e::log(BAD); e::exit(1); }

    e::serve_server_session(req_ep(), MinixSrv { roots: [(0, 0); SESSROOT_MAX] })
}

static mut WHOLE: [u8; 65536] = [0u8; 65536];
static mut DIRSCRATCH: [u8; 65536] = [0u8; 65536];
// The mounted Fs lives in .bss, NOT the (small) user stack: write_file's deep
// call chain (indirect blocks + dir_add) otherwise overflows the 128 KiB user
// stack and corrupts the Fs.sb fields (symptom: nzones reads back as 0).
static mut FS_STATIC: Fs = Fs { sb: Sb { ninodes: 0, nzones: 0, imap_blk: 0, zmap_blk: 0, firstdata: 0, inode_tbl_blk: 0 } };
static mut CACHE_LEN: usize = 0;
static mut CACHE_VALID: u8 = 0;

easyrt::easy_entry!(main);
