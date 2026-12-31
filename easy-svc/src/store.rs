//! Persistent store: three-region disk layout, immutable content-addressed
//! store, and atomic A/B generation switching for the boot manifest.
//!
//! Disk layout (512-byte sectors, sector 0 is the superblock):
//!
//! ```text
//!   sector 0                    superblock ("EASYDSK1"): region table + CRC
//!   boot region  (boot_start)   A/B boot manifest slots + `current` pointer
//!       slot A, slot B          header ("EASYBOOT") + manifest payload
//!       current                 ("EASYCUR1"): generation, slot, CRC
//!   store region (store_start)  immutable content-addressed entries
//!       superblock              ("EASYSTR1"): next_free, count, CRC
//!       index                   fixed entries { hash, start, len, used }
//!       data                    append-only blocks, referenced by hash
//!   data region  (data_start)   writable user data (raw block access)
//! ```
//!
//! The store region is append-only and content addressed by the 64-bit FNV-1a
//! image hash produced by `easy-manifests` (`image_hash`). `gc` compacts live
//! entries forward and rewrites the index. Generations are switched atomically:
//! the new manifest is staged into the inactive slot, read back and verified,
//! then the single `current` sector is rewritten (with a CRC) so a crash
//! before that write leaves the old generation active. `rollback` commits the
//! other slot again.
//!
//! This module is `no_std` and also used by `store` (ring-3 server) and host
//! tests.
#![allow(unsafe_code)]

pub const BLOCK: usize = 512;
pub const MAGIC_DISK: &[u8; 8] = b"EASYDSK1";
pub const MAGIC_BOOT: &[u8; 8] = b"EASYBOOT";
pub const MAGIC_CUR: &[u8; 8] = b"EASYCUR1";
pub const MAGIC_STORE: &[u8; 8] = b"EASYSTR1";

/// Fixed index capacity in the store region (entries).
pub const INDEX_ENTRIES: usize = 256;
/// Bytes per index entry (block aligned: 32 bytes = hash u64, start u32,
/// len u32, used u32, reserved 12; 16 entries per 512-byte block).
pub const ENTRY_BYTES: usize = 32;
pub const INDEX_BYTES: usize = INDEX_ENTRIES * ENTRY_BYTES;
pub const INDEX_BLOCKS: usize = (INDEX_BYTES + BLOCK - 1) / BLOCK;
/// Maximum payload of one staged manifest/put (boot slot limit).
pub const STAGE_MAX: usize = 128 * 1024;

/// Store wire protocol opcodes (session label).
pub const OP_GET: u32 = 0x70;
pub const OP_PUT: u32 = 0x71;
pub const OP_LIST: u32 = 0x72;
pub const OP_INFO: u32 = 0x73;
pub const OP_GC: u32 = 0x74;
pub const OP_GEN_CURRENT: u32 = 0x7D;
pub const OP_GEN_READ: u32 = 0x78;
pub const OP_GEN_STAGE: u32 = 0x79;
pub const OP_GEN_COMMIT: u32 = 0x7A;
pub const OP_GEN_SWITCH: u32 = 0x7B;
pub const OP_GEN_ROLLBACK: u32 = 0x7C;
pub const OP_READ_BLK: u32 = 0x7E;
pub const OP_WRITE_BLK: u32 = 0x7F;
/// Read `len` bytes at content-store offset `off` of `hash` directly into a
/// caller-supplied Frame (extra cap 0): `words = [hash, off, len]`.
pub const OP_GET_FRAME: u32 = 0x81;
/// Fixed VA in the store server's VSpace where the caller Frame is mapped.
#[cfg(target_arch = "riscv64")]
pub const STORE_FRAME_VA: u64 = 0x36_2000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const STORE_FRAME_VA: u64 = 0x7500_2000_0000;

/// Error codes returned by the store (match `easy_svc::errno`).
pub const E_NOENT: u32 = 2;
pub const E_IO: u32 = 5;
pub const E_INVAL: u32 = 22;
pub const E_NOSPC: u32 = 28;
pub const E_EXIST: u32 = 17;

/// Block device abstraction (512-byte blocks).
pub trait BlockDev {
    fn blocks(&self) -> usize;
    fn read(&mut self, blk: usize, out: &mut [u8; BLOCK]) -> bool;
    fn write(&mut self, blk: usize, data: &[u8; BLOCK]) -> bool;
    /// Read `out.len()/BLOCK` consecutive blocks starting at `blk` (default:
    /// one `read` per block; devices can override with a single bulk request).
    fn read_bulk(&mut self, mut blk: usize, out: &mut [u8]) -> bool {
        for chunk in out.chunks_mut(BLOCK) {
            let mut b = [0u8; BLOCK];
            if !self.read(blk, &mut b) { return false; }
            chunk.copy_from_slice(&b[..chunk.len()]);
            blk += 1;
        }
        true
    }
    /// Write `data.len()/BLOCK` consecutive blocks starting at `blk`.
    fn write_bulk(&mut self, mut blk: usize, data: &[u8]) -> bool {
        for chunk in data.chunks(BLOCK) {
            let mut b = [0u8; BLOCK];
            b[..chunk.len()].copy_from_slice(chunk);
            if !self.write(blk, &b) { return false; }
            blk += 1;
        }
        true
    }
    fn flush(&mut self) {}
}

// ---- little-endian helpers -------------------------------------------------

#[inline]
pub fn put32(b: &mut [u8], o: usize, v: u32) { if o + 4 <= b.len() { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); } }
#[inline]
pub fn put64(b: &mut [u8], o: usize, v: u64) { if o + 8 <= b.len() { b[o..o + 8].copy_from_slice(&v.to_le_bytes()); } }
#[inline]
pub fn get32(b: &[u8], o: usize) -> u32 { if o + 4 <= b.len() { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) } else { 0 } }
#[inline]
pub fn get64(b: &[u8], o: usize) -> u64 { if o + 8 <= b.len() { let mut a = [0u8; 8]; a.copy_from_slice(&b[o..o + 8]); u64::from_le_bytes(a) } else { 0 } }

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320) over `data`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// 64-bit FNV-1a content hash (same hash as the manifest `image_hash`).
pub fn content_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data { h ^= b as u64; h = h.wrapping_mul(0x0000_0100_0000_01b3); }
    h
}

// ---- region superblock -----------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub total_blocks: u32,
    pub boot_start: u32,
    pub boot_blocks: u32,
    pub store_start: u32,
    pub store_blocks: u32,
    pub data_start: u32,
    pub data_blocks: u32,
}

impl Layout {
    /// Split a device of `total_blocks` into boot / store / data regions:
    /// boot gets `boot_blocks`, store gets `store_blocks`, data the rest.
    pub fn compute(total_blocks: u32, boot_blocks: u32, store_blocks: u32) -> Option<Layout> {
        if boot_blocks < 8 || store_blocks < (1 + INDEX_BLOCKS as u32 + 1) { return None; }
        // Sector 0 holds the disk superblock; the boot region starts at block 1.
        let reserve = 1u32;
        if boot_blocks + store_blocks + reserve >= total_blocks { return None; }
        let boot_start = reserve;
        let store_start = boot_start + boot_blocks;
        let data_start = store_start + store_blocks;
        Some(Layout {
            total_blocks,
            boot_start,
            boot_blocks,
            store_start,
            store_blocks,
            data_start,
            data_blocks: total_blocks - data_start,
        })
    }

    pub fn encode(&self, b: &mut [u8; BLOCK]) {
        for x in b.iter_mut() { *x = 0; }
        b[0..8].copy_from_slice(MAGIC_DISK);
        put32(b, 8, 1);
        put32(b, 12, self.total_blocks);
        put32(b, 16, self.boot_start);
        put32(b, 20, self.boot_blocks);
        put32(b, 24, self.store_start);
        put32(b, 28, self.store_blocks);
        put32(b, 32, self.data_start);
        put32(b, 36, self.data_blocks);
        let c = crc32(&b[0..40]);
        put32(b, 40, c);
    }

    pub fn decode(b: &[u8; BLOCK]) -> Option<Layout> {
        if &b[0..8] != MAGIC_DISK { return None; }
        if get32(b, 8) != 1 { return None; }
        if get32(b, 40) != crc32(&b[0..40]) { return None; }
        Some(Layout {
            total_blocks: get32(b, 12),
            boot_start: get32(b, 16),
            boot_blocks: get32(b, 20),
            store_start: get32(b, 24),
            store_blocks: get32(b, 28),
            data_start: get32(b, 32),
            data_blocks: get32(b, 36),
        })
    }

    /// Write the superblock (sector 0) and flush.
    pub fn write(&self, dev: &mut dyn BlockDev) -> bool {
        let mut b = [0u8; BLOCK];
        self.encode(&mut b);
        dev.write(0, &b)
    }

    pub fn read(dev: &mut dyn BlockDev) -> Option<Layout> {
        let mut b = [0u8; BLOCK];
        if !dev.read(0, &mut b) { return None; }
        Layout::decode(&b)
    }
}

// ---- boot region: A/B generations + current pointer ------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootHeader {
    pub generation: u64,
    pub payload_len: u32,
    pub slot: u8,
    pub crc: u32,
}

impl BootHeader {
    pub fn encode(&self, b: &mut [u8; BLOCK]) {
        for x in b.iter_mut() { *x = 0; }
        b[0..8].copy_from_slice(MAGIC_BOOT);
        put64(b, 8, self.generation);
        put32(b, 16, self.payload_len);
        put32(b, 20, self.slot as u32);
        put32(b, 24, self.crc);
        b[28] = 1;
    }
    pub fn decode(b: &[u8; BLOCK]) -> Option<BootHeader> {
        if &b[0..8] != MAGIC_BOOT || b[28] != 1 { return None; }
        Some(BootHeader {
            generation: get64(b, 8),
            payload_len: get32(b, 16),
            slot: get32(b, 20) as u8,
            crc: get32(b, 24),
        })
    }
}

/// A/B boot manifest slots plus the `current` pointer sector.
pub struct Boot {
    pub start: u32,
    pub slot_blocks: u32,
}

impl Boot {
    pub fn new(layout: &Layout) -> Boot {
        // 2 slots + 1 current sector.
        Boot { start: layout.boot_start, slot_blocks: (layout.boot_blocks.saturating_sub(1)) / 2 }
    }
    fn slot_start(&self, slot: u8) -> Option<u32> {
        if slot > 1 { return None; }
        Some(self.start + (slot as u32) * self.slot_blocks)
    }
    fn current_block(&self) -> u32 { self.start + 2 * self.slot_blocks }

    /// Current committed generation `(generation, slot)`, CRC-checked.
    pub fn current(&self, dev: &mut dyn BlockDev) -> Option<(u64, u8)> {
        let mut b = [0u8; BLOCK];
        if !dev.read(self.current_block() as usize, &mut b) { return None; }
        if &b[0..8] != MAGIC_CUR { return None; }
        if b[24] != 1 { return None; }
        if get32(&b, 20) != crc32(&b[0..20]) { return None; }
        let gen = get64(&b, 8);
        let slot = b[16];
        if slot > 1 { return None; }
        Some((gen, slot))
    }

    fn write_current(&self, dev: &mut dyn BlockDev, gen: u64, slot: u8) -> bool {
        let mut b = [0u8; BLOCK];
        b[0..8].copy_from_slice(MAGIC_CUR);
        put64(&mut b, 8, gen);
        b[16] = slot;
        b[24] = 1;
        let c = crc32(&b[0..20]);
        put32(&mut b, 20, c);
        if !dev.write(self.current_block() as usize, &b) { return false; }
        dev.flush();
        // Read back and verify.
        match self.current(dev) { Some((g, s)) => g == gen && s == slot, None => false }
    }

    /// Maximum payload bytes per slot.
    pub fn max_payload(&self) -> usize {
        self.slot_blocks.saturating_sub(1) as usize * BLOCK
    }

    /// Stage `payload` into `slot` for `generation`; verifies on read-back.
    /// Does not change the active generation.
    pub fn stage(&self, dev: &mut dyn BlockDev, slot: u8, generation: u64, payload: &[u8]) -> bool {
        let st = match self.slot_start(slot) { Some(v) => v, None => return false };
        if payload.len() > self.max_payload() { return false; }
        let hdr = BootHeader { generation, payload_len: payload.len() as u32, slot, crc: crc32(payload) };
        let mut b = [0u8; BLOCK];
        hdr.encode(&mut b);
        if !dev.write(st as usize, &b) { return false; }
        let blocks = (payload.len() + BLOCK - 1) / BLOCK;
        for i in 0..blocks {
            let mut d = [0u8; BLOCK];
            let off = i * BLOCK;
            let n = (payload.len() - off).min(BLOCK);
            d[..n].copy_from_slice(&payload[off..off + n]);
            if !dev.write((st + 1 + i as u32) as usize, &d) { return false; }
        }
        dev.flush();
        // Verify what is on disk.
        match self.read_slot(dev, slot) {
            Some((g, len, ok)) => ok && g == generation && len == payload.len(),
            None => false,
        }
    }

    /// Read the slot's header + payload length and verify the payload CRC.
    /// Returns `(generation, payload_len, crc_ok)`.
    pub fn read_slot(&self, dev: &mut dyn BlockDev, slot: u8) -> Option<(u64, usize, bool)> {
        let st = self.slot_start(slot)?;
        let mut b = [0u8; BLOCK];
        if !dev.read(st as usize, &mut b) { return None; }
        let hdr = BootHeader::decode(&b)?;
        if hdr.slot != slot { return None; }
        if hdr.payload_len as usize > self.max_payload() { return None; }
        let mut crc = CrcAcc::new();
        let blocks = (hdr.payload_len as usize + BLOCK - 1) / BLOCK;
        for i in 0..blocks {
            if !dev.read((st + 1 + i as u32) as usize, &mut b) { return None; }
            let off = i * BLOCK;
            let n = (hdr.payload_len as usize - off).min(BLOCK);
            crc.update(&b[..n]);
        }
        Some((hdr.generation, hdr.payload_len as usize, crc.finish() == hdr.crc))
    }

    /// Read the committed (or given) slot's payload into `out`.
    pub fn read_payload(&self, dev: &mut dyn BlockDev, slot: u8, out: &mut [u8]) -> Option<(u64, usize)> {
        let st = self.slot_start(slot)?;
        let mut b = [0u8; BLOCK];
        if !dev.read(st as usize, &mut b) { return None; }
        let hdr = BootHeader::decode(&b)?;
        if hdr.slot != slot || hdr.payload_len as usize > out.len() { return None; }
        let blocks = (hdr.payload_len as usize + BLOCK - 1) / BLOCK;
        let mut crc = CrcAcc::new();
        for i in 0..blocks {
            if !dev.read((st + 1 + i as u32) as usize, &mut b) { return None; }
            let off = i * BLOCK;
            let n = (hdr.payload_len as usize - off).min(BLOCK);
            out[off..off + n].copy_from_slice(&b[..n]);
            crc.update(&b[..n]);
        }
        if crc.finish() != hdr.crc { return None; }
        Some((hdr.generation, hdr.payload_len as usize))
    }

    /// Atomically make `(generation, slot)` current (single sector rewrite).
    pub fn commit(&self, dev: &mut dyn BlockDev, generation: u64, slot: u8) -> bool {
        // The slot must hold a valid, verified manifest of that generation.
        match self.read_slot(dev, slot) {
            Some((g, _, ok)) if ok && g == generation => {}
            _ => return false,
        }
        self.write_current(dev, generation, slot)
    }

    /// Stage `payload` as `generation` into the inactive slot, verify, and
    /// atomically commit it. Returns the new active slot.
    pub fn switch(&self, dev: &mut dyn BlockDev, generation: u64, payload: &[u8]) -> Option<u8> {
        let active = self.current(dev).map(|(_, s)| s).unwrap_or(1);
        let slot = active ^ 1;
        if !self.stage(dev, slot, generation, payload) { return None; }
        if !self.commit(dev, generation, slot) { return None; }
        Some(slot)
    }

    /// Roll back to the other slot's generation if it holds a valid manifest.
    /// Returns the generation now active.
    pub fn rollback(&self, dev: &mut dyn BlockDev) -> Option<u64> {
        let (_, active) = self.current(dev)?;
        let other = active ^ 1;
        let (gen, _, ok) = self.read_slot(dev, other)?;
        if !ok { return None; }
        if !self.write_current(dev, gen, other) { return None; }
        Some(gen)
    }
}

struct CrcAcc { crc: u32 }
impl CrcAcc {
    fn new() -> CrcAcc { CrcAcc { crc: 0xFFFF_FFFF } }
    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.crc ^= b as u32;
            for _ in 0..8 {
                let mask = (self.crc & 1).wrapping_neg();
                self.crc = (self.crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    fn finish(&self) -> u32 { !self.crc }
}

// ---- content-addressed store region ---------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    hash: u64,
    start: u32,
    len: u64,
    used: bool,
}

impl Entry {
    fn encode(&self, b: &mut [u8]) {
        put64(b, 0, self.hash);
        put32(b, 24, 0);
        put32(b, 28, 0);
        put32(b, 8, self.start);
        put32(b, 12, self.len as u32);
        put32(b, 16, if self.used { 1 } else { 0 });
        put32(b, 20, (self.len >> 32) as u32);
    }
    fn decode(b: &[u8]) -> Entry {
        let lo = get32(b, 12) as u64;
        let hi = get32(b, 20) as u64;
        Entry { hash: get64(b, 0), start: get32(b, 8), len: lo | (hi << 32), used: get32(b, 16) != 0 }
    }
}

#[derive(Clone, Copy)]
struct StoreHdr {
    total_blocks: u32,
    next_free: u32,
    count: u32,
}

const EMPTY_ENTRY: Entry = Entry { hash: 0, start: 0, len: 0, used: false };

/// In-memory copy of the fixed `INDEX_ENTRIES` on-disk index table. Loading
/// it costs one `read_bulk` of `INDEX_BYTES` (8 KiB = 16 blocks); afterwards
/// hash lookups scan the cached table with zero disk reads. Previously every
/// `find()` re-read all 256 entries (one block read per entry — 256 block
/// reads per `OP_GET`), which made large-rootfs metadata lookups O(n*256) in
/// virtio-blk round trips (issue #3).
struct IndexCache {
    valid: bool,
    entries: [Entry; INDEX_ENTRIES],
}

pub struct ContentStore {
    pub start: u32,
    pub blocks: u32,
    /// First block (relative to `start`) of the data area.
    pub data_off: u32,
    /// Cached parsed index table (interior mutability: all public methods
    /// take `&self`, and callers are single-threaded per store instance).
    cache: core::cell::UnsafeCell<IndexCache>,
}

// The ring-3 store server and the host tools use a `ContentStore` from a
// single thread only; `Sync` is not needed for `&mut`/`&` access there.
impl ContentStore {
    pub fn new(layout: &Layout) -> ContentStore {
        ContentStore {
            start: layout.store_start,
            blocks: layout.store_blocks,
            data_off: 1 + INDEX_BLOCKS as u32,
            cache: core::cell::UnsafeCell::new(IndexCache {
                valid: false,
                entries: [EMPTY_ENTRY; INDEX_ENTRIES],
            }),
        }
    }

    fn cache(&self) -> &mut IndexCache { unsafe { &mut *self.cache.get() } }

    fn invalidate(&self) { self.cache().valid = false; }

    /// Load the on-disk index into the cache once (one bulk read of the whole
    /// 8 KiB index region). Returns false on I/O failure.
    fn ensure_index(&self, dev: &mut dyn BlockDev) -> bool {
        if self.cache().valid { return true; }
        let mut buf = [0u8; INDEX_BYTES];
        let blk = (self.start + 1) as usize;
        if !dev.read_bulk(blk, &mut buf) { return false; }
        let c = self.cache();
        for i in 0..INDEX_ENTRIES {
            c.entries[i] = Entry::decode(&buf[i * ENTRY_BYTES..i * ENTRY_BYTES + ENTRY_BYTES]);
        }
        c.valid = true;
        true
    }

    fn data_blocks(&self) -> u32 { self.blocks.saturating_sub(self.data_off) }
    fn cap_blocks(&self) -> u32 { self.data_off + self.data_blocks() }

    fn read_super(&self, dev: &mut dyn BlockDev) -> Option<StoreHdr> {
        let mut b = [0u8; BLOCK];
        if !dev.read(self.start as usize, &mut b) { return None; }
        if &b[0..8] != MAGIC_STORE || b[36] != 1 { return None; }
        if get32(&b, 32) != crc32(&b[0..32]) { return None; }
        Some(StoreHdr { total_blocks: get32(&b, 8), next_free: get32(&b, 12), count: get32(&b, 16) })
    }

    fn write_super(&self, dev: &mut dyn BlockDev, h: StoreHdr) -> bool {
        let mut b = [0u8; BLOCK];
        b[0..8].copy_from_slice(MAGIC_STORE);
        put32(&mut b, 8, h.total_blocks);
        put32(&mut b, 12, h.next_free);
        put32(&mut b, 16, h.count);
        put32(&mut b, 20, self.data_off);
        b[36] = 1;
        let c = crc32(&b[0..32]);
        put32(&mut b, 32, c);
        if !dev.write(self.start as usize, &b) { return false; }
        dev.flush();
        true
    }

    /// Format an empty store region (superblock only; index/data are zeroed on
    /// demand as blocks are appended).
    pub fn format(&self, dev: &mut dyn BlockDev) -> bool {
        if self.blocks <= self.data_off { return false; }
        let h = StoreHdr { total_blocks: self.blocks, next_free: self.data_off, count: 0 };
        if !self.write_super(dev, h) { return false; }
        // Zero the index blocks so no stale entries survive.
        let zero = [0u8; BLOCK];
        for i in 0..INDEX_BLOCKS {
            if !dev.write((self.start + 1 + i as u32) as usize, &zero) { return false; }
        }
        self.invalidate();
        dev.flush();
        true
    }

    /// Read index entry `i` from the cached table (loading the index once).
    fn load_entry(&self, dev: &mut dyn BlockDev, i: usize) -> Option<Entry> {
        if i >= INDEX_ENTRIES { return None; }
        if !self.ensure_index(dev) { return None; }
        Some(self.cache().entries[i])
    }

    fn store_entry(&self, dev: &mut dyn BlockDev, i: usize, e: Entry) -> bool {
        let byte_off = i * ENTRY_BYTES;
        let blk = self.start + 1 + (byte_off / BLOCK) as u32;
        let in_blk = byte_off % BLOCK;
        let mut b = [0u8; BLOCK];
        if !dev.read(blk as usize, &mut b) { return false; }
        e.encode(&mut b[in_blk..in_blk + ENTRY_BYTES]);
        let ok = dev.write(blk as usize, &b);
        self.invalidate();
        ok
    }

    fn find(&self, dev: &mut dyn BlockDev, hash: u64) -> Option<(usize, Entry)> {
        if !self.ensure_index(dev) { return None; }
        let c = self.cache();
        for i in 0..INDEX_ENTRIES {
            let e = c.entries[i];
            if e.used && e.hash == hash { return Some((i, e)); }
        }
        None
    }

    /// Stored bytes for `hash`, or None.
    pub fn len(&self, dev: &mut dyn BlockDev, hash: u64) -> Option<u64> {
        self.find(dev, hash).map(|(_, e)| e.len)
    }

    pub fn contains(&self, dev: &mut dyn BlockDev, hash: u64) -> bool { self.len(dev, hash).is_some() }

    /// Number of stored entries.
    pub fn count(&self, dev: &mut dyn BlockDev) -> u32 {
        self.read_super(dev).map(|h| h.count).unwrap_or(0)
    }

    /// Free data blocks.
    pub fn free_blocks(&self, dev: &mut dyn BlockDev) -> u32 {
        match self.read_super(dev) {
            Some(h) => self.cap_blocks().saturating_sub(h.next_free),
            None => 0,
        }
    }

    /// Streaming put: reserve index slot + contiguous data blocks for an object
    /// of `total_len` bytes without staging the object in memory. Returns
    /// `(start_block_relative, total_blocks)`; the caller writes blocks with
    /// `write_put_block`, then calls `finish_put`.
    pub fn begin_put(&self, dev: &mut dyn BlockDev, hash: u64, total_len: u64) -> Result<(u32, u32), u32> {
        let h = self.read_super(dev).ok_or(E_IO)?;
        if let Some((_, e)) = self.find(dev, hash) {
            if e.len == total_len { return Err(E_EXIST); }
            return Err(E_EXIST);
        }
        if total_len == 0 { return Err(E_INVAL); }
        let need64 = (total_len + BLOCK as u64 - 1) / BLOCK as u64;
        if need64 > u32::MAX as u64 { return Err(E_INVAL); }
        let need = need64 as u32;
        if h.next_free as u64 + need as u64 > self.cap_blocks() as u64 || h.count as usize >= INDEX_ENTRIES { return Err(E_NOSPC); }
        let mut slot = None;
        for i in 0..INDEX_ENTRIES {
            match self.load_entry(dev, i) {
                Some(e) if e.used => {}
                _ => { slot = Some(i); break; }
            }
        }
        let slot = slot.ok_or(E_NOSPC)?;
        // Remember the slot by encoding a provisional (unused) entry so
        // finish_put can find it via the caller's hash.
        let e = Entry { hash, start: h.next_free, len: total_len, used: false };
        if !self.store_entry(dev, slot, e) { return Err(E_IO); }
        let nh = StoreHdr { total_blocks: h.total_blocks, next_free: h.next_free + need, count: h.count + 1 };
        if !self.write_super(dev, nh) { return Err(E_IO); }
        Ok((h.next_free, need))
    }

    /// Complete a streaming put started by `begin_put`: mark the entry used and
    /// flush the device. `total_len` must match the reserved length.
    pub fn finish_put(&self, dev: &mut dyn BlockDev, hash: u64, total_len: u64) -> Result<(), u32> {
        for i in 0..INDEX_ENTRIES {
            if let Some(mut e) = self.load_entry(dev, i) {
                if e.hash == hash && e.len == total_len && !e.used {
                    e.used = true;
                    if !self.store_entry(dev, i, e) { return Err(E_IO); }
                    dev.flush();
                    return Ok(());
                }
            }
        }
        Err(E_IO)
    }

    /// Store `data` under `hash` (content addressed, immutable). An existing
    /// entry with the same content is a no-op. Returns Ok(existing_or_new) or
    /// an errno.
    pub fn put(&self, dev: &mut dyn BlockDev, hash: u64, data: &[u8]) -> Result<(), u32> {
        if data.is_empty() { return Err(E_INVAL); }
        let len = data.len();
        self.put_blocks(dev, hash, len as u64, |off, b| {
            let o = off as usize;
            if o >= len { return false; }
            let n = (len - o).min(BLOCK);
            b[..n].copy_from_slice(&data[o..o + n]);
            true
        })
    }

    /// Store a large object of `total_len` bytes without holding it in memory:
    /// `fill(byte_off, &mut block)` fills one 512-byte block. Used for disk
    /// images (e.g. a multi-GB rootfs blob) written by host tools.
    pub fn put_blocks(&self, dev: &mut dyn BlockDev, hash: u64, total_len: u64, mut fill: impl FnMut(u64, &mut [u8; BLOCK]) -> bool) -> Result<(), u32> {
        let h = self.read_super(dev).ok_or(E_IO)?;
        if let Some((_, e)) = self.find(dev, hash) {
            if e.len == total_len { return Ok(()); }
            return Err(E_EXIST);
        }
        if total_len == 0 { return Err(E_INVAL); }
        let need64 = (total_len + BLOCK as u64 - 1) / BLOCK as u64;
        if need64 > u32::MAX as u64 { return Err(E_INVAL); }
        let need = need64 as u32;
        if h.next_free as u64 + need as u64 > self.cap_blocks() as u64 || h.count as usize >= INDEX_ENTRIES { return Err(E_NOSPC); }
        // Find a free index slot.
        let mut slot = None;
        for i in 0..INDEX_ENTRIES {
            match self.load_entry(dev, i) {
                Some(e) if e.used => {}
                _ => { slot = Some(i); break; }
            }
        }
        let slot = slot.ok_or(E_NOSPC)?;
        let start = h.next_free;
        for i in 0..need as usize {
            let mut b = [0u8; BLOCK];
            if !fill((i as u64) * BLOCK as u64, &mut b) { return Err(E_IO); }
            if !dev.write((self.start + start + i as u32) as usize, &b) { return Err(E_IO); }
        }
        let e = Entry { hash, start, len: total_len, used: true };
        if !self.store_entry(dev, slot, e) { return Err(E_IO); }
        let nh = StoreHdr { total_blocks: h.total_blocks, next_free: h.next_free + need, count: h.count + 1 };
        if !self.write_super(dev, nh) { return Err(E_IO); }
        dev.flush();
        Ok(())
    }

    /// Locate a content-store entry: `(start_block_abs, len_bytes)`.
    pub fn entry(&self, dev: &mut dyn BlockDev, hash: u64) -> Option<(u32, u64)> {
        self.find(dev, hash).map(|(_, e)| (self.start + e.start, e.len))
    }

    /// Read up to `out.len()` bytes of `hash` starting at `off`.
    ///
    /// Whole aligned block runs are bulk-read in chunks (one `read_bulk`
    /// device request per chunk) so misaligned or short reads (e.g. a 896-byte
    /// reply or an arbitrary `OP_GET_FRAME` offset) never split into separate
    /// head/tail single-block requests (issue #8). For aligned reads the bulk
    /// request writes directly into `out`.
    pub fn read(&self, dev: &mut dyn BlockDev, hash: u64, off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let (_, e) = self.find(dev, hash).ok_or(E_NOENT)?;
        let off64 = off as u64;
        if off64 >= e.len { return Ok(0); }
        let n = out.len().min((e.len - off64) as usize);
        let end = off + n;
        let mut done = 0usize;
        // Scratch for misaligned spans: small, because one read of
        // `TMP_BLOCKS` blocks starting mid-block always realigns `pos` to a
        // block boundary, after which the aligned branch below bulk-reads the
        // rest of the request directly into `out` (no 32 KiB cap — issue #24).
        const TMP_BLOCKS: usize = 4;
        let mut tmp = [0u8; TMP_BLOCKS * BLOCK];
        let mut pos = off;
        while pos < end {
            let in_blk = pos % BLOCK;
            if in_blk == 0 {
                let remaining = end - pos;
                // Aligned run: bulk-read the WHOLE run directly into `out`
                // (tail bytes stay for the short-tail branch below).
                if remaining >= BLOCK {
                    let whole = (remaining / BLOCK) * BLOCK;
                    let blk = e.start + (pos / BLOCK) as u32;
                    if !dev.read_bulk((self.start + blk) as usize, &mut out[done..done + whole]) {
                        return Err(E_IO);
                    }
                    pos += whole; done += whole;
                    continue;
                }
            }
            // Misaligned or short tail: bulk-read the covering block span into
            // the scratch buffer in one request and copy the intersection.
            let blk = e.start + (pos / BLOCK) as u32;
            let want = end - pos;
            let blocks_needed = (in_blk + want + BLOCK - 1) / BLOCK;
            let nb = blocks_needed.min(TMP_BLOCKS);
            if !dev.read_bulk((self.start + blk) as usize, &mut tmp[..nb * BLOCK]) {
                return Err(E_IO);
            }
            let avail = nb * BLOCK - in_blk;
            let take = want.min(avail);
            out[done..done + take].copy_from_slice(&tmp[in_blk..in_blk + take]);
            pos += take; done += take;
        }
        Ok(done)
    }

    /// List entries as 16-byte records `(hash le64, len le64)` into `out`.
    /// Returns the number of entries written (bounded by `out`).
    pub fn list(&self, dev: &mut dyn BlockDev, out: &mut [u8]) -> usize {
        let max = out.len() / 16;
        let mut n = 0usize;
        for i in 0..INDEX_ENTRIES {
            if n >= max { break; }
            if let Some(e) = self.load_entry(dev, i) {
                if e.used {
                    put64(out, n * 16, e.hash);
                    put64(out, n * 16 + 8, e.len);
                    n += 1;
                }
            }
        }
        n
    }

    /// Garbage collect: drop every entry whose hash is not in `keep`, compact
    /// the remaining data forward, and rewrite the index/superblock. Returns
    /// the number of removed entries.
    pub fn gc(&self, dev: &mut dyn BlockDev, keep: &[u64]) -> Result<u32, u32> {
        let h = self.read_super(dev).ok_or(E_IO)?;
        let mut entries: [Entry; INDEX_ENTRIES] = [Entry { hash: 0, start: 0, len: 0, used: false }; INDEX_ENTRIES];
        for i in 0..INDEX_ENTRIES {
            entries[i] = match self.load_entry(dev, i) {
                Some(e) if e.used => e,
                _ => Entry { hash: 0, start: 0, len: 0, used: false },
            };
        }
        // Sort live entries by their current start block (insertion sort, no
        // allocation) so in-place forward compaction never overwrites live data.
        let mut live: [usize; INDEX_ENTRIES] = [0; INDEX_ENTRIES];
        let mut nl = 0usize;
        for i in 0..INDEX_ENTRIES {
            if entries[i].used { live[nl] = i; nl += 1; }
        }
        for a in 1..nl {
            let k = live[a];
            let mut b = a;
            while b > 0 && entries[live[b - 1]].start > entries[k].start {
                live[b] = live[b - 1];
                b -= 1;
            }
            live[b] = k;
        }
        let mut next = self.data_off;
        let mut removed = 0u32;
        let mut new_index: [Entry; INDEX_ENTRIES] = [Entry { hash: 0, start: 0, len: 0, used: false }; INDEX_ENTRIES];
        for a in 0..nl {
            let idx = live[a];
            let e = entries[idx];
            let keep_it = keep.iter().any(|&k| k == e.hash);
            if !keep_it { removed += 1; continue; }
            let nb = ((e.len + BLOCK as u64 - 1) / BLOCK as u64) as u32;
            if nb > 0 && next != e.start {
                // Move blocks forward (dest <= src).
                for i in 0..nb {
                    let mut b = [0u8; BLOCK];
                    if !dev.read((self.start + e.start + i) as usize, &mut b) { return Err(E_IO); }
                    if !dev.write((self.start + next + i) as usize, &b) { return Err(E_IO); }
                }
            }
            new_index[idx] = Entry { hash: e.hash, start: next, len: e.len, used: true };
            next += nb;
        }
        // Rewrite the whole index from the compacted table.
        let zero = [0u8; BLOCK];
        for i in 0..INDEX_BLOCKS {
            if !dev.write((self.start + 1 + i as u32) as usize, &zero) { return Err(E_IO); }
        }
        for i in 0..INDEX_ENTRIES {
            if new_index[i].used {
                if !self.store_entry(dev, i, new_index[i]) { return Err(E_IO); }
            }
        }
        let count = (nl as u32).saturating_sub(removed);
        if !self.write_super(dev, StoreHdr { total_blocks: h.total_blocks, next_free: next, count }) { return Err(E_IO); }
        self.invalidate();
        dev.flush();
        Ok(removed)
    }
}

/// Store client (root task / userland manager): synchronous chunked requests
/// over the IF_STORE endpoint.
pub mod client {
    use super::*;
    use easyrt as e;
    pub const MAX_CHUNK: usize = 448; // 56 words (safely below the 120-word message)
    pub struct StoreClient {
        pub ep: u64,
    }
    fn word_copy(words: &mut [u64], at: usize, data: &[u8]) {
        unsafe {
            let dst = words.as_mut_ptr().add(at) as *mut u8;
            for i in 0..data.len() { *dst.add(i) = data[i]; }
        }
    }
    fn call(ep: u64, op: u32, words: &[u64], reply: &mut [u64]) -> Result<usize, u32> {
        unsafe {
            let info = e::mi_new(op as u64, 0, 0, words.len() as u64);
            let o = e::call(ep, info, words, &[]);
            // A syscall error reply has the error code in the MessageInfo label.
            if e::mi_label(o) != 0 { return Err(E_IO); }
            let mut tmp = [0u64; 120];
            let (ri, _) = e::ipc_get_msg(&mut tmp);
            let n = e::mi_length(ri) as usize;
            for i in 0..n.min(tmp.len()).min(reply.len()) { reply[i] = tmp[i]; }
            Ok(n)
        }
    }
    impl StoreClient {
        pub fn new(ep: u64) -> StoreClient { StoreClient { ep } }
        #[inline]
        fn ok(v: u64) -> Result<u64, u32> {
            if v & (1u64 << 63) != 0 { Err((v & 0xffff_ffff) as u32) } else { Ok(v) }
        }
        /// `(total_blocks, free_blocks, entries)`.
        pub fn info(&self) -> Result<(u64, u64, u64), u32> {
            let mut rep = [0u64; 8];
            call(self.ep, OP_INFO, &[], &mut rep)?;
            Ok((rep[0], rep[1], rep[2]))
        }
        pub fn put(&self, hash: u64, data: &[u8]) -> Result<(), u32> {
            if data.is_empty() || data.len() > STAGE_MAX { return Err(E_INVAL); }
            let mut off = 0usize;
            while off < data.len() {
                let n = (data.len() - off).min(MAX_CHUNK);
                let nw = (n + 7) / 8;
                let mut words = [0u64; 4 + 56];
                words[0] = hash; words[1] = off as u64; words[2] = data.len() as u64; words[3] = nw as u64;
                word_copy(&mut words, 4, &data[off..off + n]);
                let mut rep = [0u64; 4];
                call(self.ep, OP_PUT, &words[..4 + nw], &mut rep)?;
                Self::ok(rep[0])?;
                off += n;
            }
            Ok(())
        }
        pub fn get(&self, hash: u64, out: &mut [u8]) -> Result<usize, u32> {
            let mut off = 0usize;
            let mut total = usize::MAX;
            while off < out.len() {
                let want = (out.len() - off).min(MAX_CHUNK);
                let words = [hash, off as u64, want as u64];
                let mut rep = [0u64; 120];
                call(self.ep, OP_GET, &words, &mut rep)?;
                let n = Self::ok(rep[0])? as usize;
                if n == 0 { break; }
                unsafe {
                    let src = rep.as_ptr().add(1) as *const u8;
                    for i in 0..n.min(want) { out[off + i] = *src.add(i); }
                }
                off += n;
                if n < want { break; }
                let _ = &mut total;
            }
            Ok(off)
        }
        pub fn gc(&self, keep: &[u64]) -> Result<u64, u32> {
            let mut words = [0u64; 17];
            let n = keep.len().min(16);
            words[0] = n as u64;
            for i in 0..n { words[1 + i] = keep[i]; }
            let mut rep = [0u64; 4];
            call(self.ep, OP_GC, &words[..1 + n], &mut rep)?;
            Self::ok(rep[0])
        }
        /// `(generation, slot, payload_len, crc_ok)` of the active manifest.
        pub fn current(&self) -> Result<(u64, u8, usize, bool), u32> {
            let mut rep = [0u64; 8];
            call(self.ep, OP_GEN_CURRENT, &[], &mut rep)?;
            if rep[0] == 0 { return Err(E_NOENT); }
            Ok((rep[1], rep[2] as u8, rep[3] as usize, rep[4] != 0))
        }
        /// Read the active manifest bytes into `out`; returns `(generation, len)`.
        pub fn read_current(&self, out: &mut [u8]) -> Result<(u64, usize), u32> {
            self.read_slot(0xff, out)
        }
        /// Generation id of a specific slot, without reading the payload.
        pub fn slot_generation(&self, slot: u8) -> Result<u64, u32> {
            let words = [0u64, 16u64, slot as u64];
            let mut rep = [0u64; 8];
            call(self.ep, OP_GEN_READ, &words, &mut rep)?;
            Self::ok(rep[0])?;
            Ok(rep[2])
        }
        /// Read a specific A/B slot's manifest bytes (0xff = active slot).
        pub fn read_slot(&self, slot: u8, out: &mut [u8]) -> Result<(u64, usize), u32> {
            let mut off = 0usize;
            #[allow(unused_assignments)]
            let mut gen = 0u64;
            loop {
                let want = (out.len() - off).min(MAX_CHUNK);
                let words = [off as u64, want as u64, slot as u64];
                let mut rep = [0u64; 120];
                call(self.ep, OP_GEN_READ, &words, &mut rep)?;
                let n = Self::ok(rep[0])? as usize;
                let total = rep[1] as usize;
                gen = rep[2];
                if total > out.len() { return Err(E_NOSPC); }
                if n > 0 {
                    unsafe {
                        let src = rep.as_ptr().add(3) as *const u8;
                        for i in 0..n { out[off + i] = *src.add(i); }
                    }
                    off += n;
                }
                if off >= total || n == 0 { break; }
            }
            Ok((gen, off))
        }
        pub fn stage(&self, generation: u64, slot: u8, payload: &[u8]) -> Result<(), u32> {
            if payload.is_empty() || payload.len() > STAGE_MAX { return Err(E_INVAL); }
            let mut off = 0usize;
            while off < payload.len() {
                let n = (payload.len() - off).min(MAX_CHUNK);
                let nw = (n + 7) / 8;
                let mut words = [0u64; 5 + 56];
                words[0] = generation; words[1] = off as u64; words[2] = payload.len() as u64;
                words[3] = slot as u64; words[4] = nw as u64;
                word_copy(&mut words, 5, &payload[off..off + n]);
                let mut rep = [0u64; 4];
                call(self.ep, OP_GEN_STAGE, &words[..5 + nw], &mut rep)?;
                Self::ok(rep[0])?;
                off += n;
            }
            Ok(())
        }
        pub fn commit(&self, generation: u64, slot: u8) -> Result<(), u32> {
            let words = [generation, slot as u64];
            let mut rep = [0u64; 4];
            call(self.ep, OP_GEN_COMMIT, &words, &mut rep)?;
            Self::ok(rep[0])?;
            Ok(())
        }
        /// Atomically activate the staged slot for `generation`.
        pub fn switch(&self, generation: u64, slot: u8) -> Result<(), u32> {
            let words = [generation, slot as u64];
            let mut rep = [0u64; 4];
            call(self.ep, OP_GEN_SWITCH, &words, &mut rep)?;
            Self::ok(rep[0])?;
            Ok(())
        }
        /// Roll back to the other slot; returns the newly active generation.
        pub fn rollback(&self) -> Result<u64, u32> {
            let mut rep = [0u64; 4];
            call(self.ep, OP_GEN_ROLLBACK, &[], &mut rep)?;
            Self::ok(rep[0])?;
            Ok(rep[1])
        }
    }
}
