//! Host tests for the persistent store: layout, content-addressed put/read/
//! list/gc, and atomic A/B generation switching/rollback.

extern crate std;
use super::store::*;
use std::vec;
use std::vec::Vec;

struct MemDev { blocks: Vec<[u8; BLOCK]> }
impl MemDev {
    fn new(n: usize) -> MemDev { MemDev { blocks: vec![[0u8; BLOCK]; n] } }
}
impl BlockDev for MemDev {
    fn blocks(&self) -> usize { self.blocks.len() }
    fn read(&mut self, blk: usize, out: &mut [u8; BLOCK]) -> bool {
        if blk >= self.blocks.len() { return false; }
        *out = self.blocks[blk];
        true
    }
    fn write(&mut self, blk: usize, data: &[u8; BLOCK]) -> bool {
        if blk >= self.blocks.len() { return false; }
        self.blocks[blk] = *data;
        true
    }
}

fn mk_store(total: u32) -> (MemDev, Layout, Boot, ContentStore) {
    let layout = Layout::compute(total, 64, 256).unwrap();
    let mut dev = MemDev::new(total as usize);
    assert!(layout.write(&mut dev));
    let boot = Boot::new(&layout);
    let cs = ContentStore::new(&layout);
    assert!(cs.format(&mut dev));
    (dev, layout, boot, cs)
}

#[test]
fn layout_superblock_roundtrip() {
    let (mut dev, layout, _, _) = mk_store(1024);
    assert_eq!(Layout::read(&mut dev).unwrap(), layout);
    assert_eq!(layout.boot_start, 1);
    assert_eq!(layout.store_start, 65);
    assert_eq!(layout.data_start, 321);
    assert_eq!(layout.data_blocks, 703);
    // Corrupt CRC -> rejected.
    dev.blocks[0][20] ^= 0xff;
    assert!(Layout::read(&mut dev).is_none());
}

#[test]
fn content_store_put_read_list_gc() {
    let (mut dev, _, _, cs) = mk_store(1024);
    let a: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let b: Vec<u8> = (0..700u32).map(|i| (i % 7) as u8).collect();
    let ha = content_hash(&a);
    let hb = content_hash(&b);
    assert!(cs.put(&mut dev, ha, &a).is_ok());
    assert!(cs.put(&mut dev, hb, &b).is_ok());
    // Immutable: same hash + same len is a no-op, different len conflicts.
    assert!(cs.put(&mut dev, ha, &a).is_ok());
    assert_eq!(cs.put(&mut dev, ha, &b), Err(E_EXIST));
    assert_eq!(cs.count(&mut dev), 2);
    // Direct read at offset.
    assert_eq!(cs.len(&mut dev, ha), Some(a.len() as u64));
    let mut out = vec![0u8; a.len()];
    assert_eq!(cs.read(&mut dev, ha, 0, &mut out), Ok(a.len()));
    assert_eq!(out, a);
    let mut part = [0u8; 33];
    assert_eq!(cs.read(&mut dev, ha, 100, &mut part), Ok(33));
    assert_eq!(&part[..], &a[100..133]);
    // Missing hash.
    assert_eq!(cs.read(&mut dev, 0xdead, 0, &mut part), Err(E_NOENT));
    // List.
    let mut list = [0u8; 256];
    let n = cs.list(&mut dev, &mut list);
    assert_eq!(n, 2);
    let l0 = get64(&list, 0); let l1 = get64(&list, 16);
    assert!((l0 == ha && l1 == hb) || (l0 == hb && l1 == ha));
    // GC keeping only b removes a and compacts b to the data start.
    let removed = cs.gc(&mut dev, &[hb]).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(cs.count(&mut dev), 1);
    assert_eq!(cs.len(&mut dev, ha), None);
    let mut outb = vec![0u8; b.len()];
    assert_eq!(cs.read(&mut dev, hb, 0, &mut outb), Ok(b.len()));
    assert_eq!(outb, b);
    let n2 = cs.list(&mut dev, &mut list);
    assert_eq!(n2, 1);
    assert_eq!(get64(&list, 0), hb);
    // The freed space is reusable: put a again.
    assert!(cs.put(&mut dev, ha, &a).is_ok());
    assert_eq!(cs.count(&mut dev), 2);
}

#[test]
fn content_store_full_returns_enospc() {
    let mut dev = MemDev::new(1024);
    // Tiny store: 256 data blocks only.
    let layout = Layout::compute(1024, 64, 1 + INDEX_BLOCKS as u32 + 4).unwrap();
    assert!(layout.write(&mut dev));
    let cs = ContentStore::new(&layout);
    assert!(cs.format(&mut dev));
    let big = [7u8; BLOCK * 5];
    assert_eq!(cs.put(&mut dev, 1, &big), Err(E_NOSPC));
    let small = [7u8; BLOCK * 4];
    assert!(cs.put(&mut dev, 2, &small).is_ok());
    assert_eq!(cs.put(&mut dev, 3, &[1u8; 1]), Err(E_NOSPC));
}

#[test]
fn boot_ab_switch_and_rollback() {
    let (mut dev, _, boot, _) = mk_store(1024);
    assert!(boot.current(&mut dev).is_none());
    let m1 = b"EASYSVM2-generation-1-payload";
    let m2 = b"EASYSVM2-generation-2-payload-longer";
    // Switch to gen 1: active slot 1 (since no current -> starts at 0^1).
    let s1 = boot.switch(&mut dev, 1, m1).unwrap();
    assert_eq!(boot.current(&mut dev), Some((1, s1)));
    let mut out = [0u8; 128];
    let (g, n) = boot.read_payload(&mut dev, s1, &mut out).unwrap();
    assert_eq!(g, 1);
    assert_eq!(&out[..n], m1);
    // Switch to gen 2 lands in the other slot and becomes current.
    let s2 = boot.switch(&mut dev, 2, m2).unwrap();
    assert_ne!(s1, s2);
    assert_eq!(boot.current(&mut dev), Some((2, s2)));
    let (g, n) = boot.read_payload(&mut dev, s2, &mut out).unwrap();
    assert_eq!(g, 2);
    assert_eq!(&out[..n], m2);
    // Old slot still holds gen 1 -> rollback reactivates it.
    assert_eq!(boot.rollback(&mut dev), Some(1));
    assert_eq!(boot.current(&mut dev), Some((1, s1)));
    // Rollback again goes forward to gen 2 again.
    assert_eq!(boot.rollback(&mut dev), Some(2));
    assert_eq!(boot.current(&mut dev), Some((2, s2)));
    // A corrupted payload is rejected on read and cannot be committed.
    let st = boot.start + s2 as u32 * boot.slot_blocks;
    dev.blocks[(st + 1) as usize][0] ^= 0xff;
    assert!(boot.read_payload(&mut dev, s2, &mut out).is_none());
    assert!(!boot.commit(&mut dev, 2, s2));
}

#[test]
fn crc32_known_vector() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(content_hash(b""), 0xcbf2_9ce4_8422_2325);
}

/// Counting block device wrapper: proves ContentStore lookups do not re-read
/// the 256-entry index on every OP_GET (issue #3).
struct CountDev { inner: MemDev, reads: std::cell::Cell<usize> }
impl BlockDev for CountDev {
    fn blocks(&self) -> usize { self.inner.blocks() }
    fn read(&mut self, blk: usize, out: &mut [u8; BLOCK]) -> bool {
        self.reads.set(self.reads.get() + 1);
        self.inner.read(blk, out)
    }
    fn write(&mut self, blk: usize, data: &[u8; BLOCK]) -> bool { self.inner.write(blk, data) }
}

/// Issues #8: a misaligned 896-byte (or arbitrary) `ContentStore::read` must
/// coalesce its head and tail into bulk reads instead of emitting one single
/// block request per edge. The default BlockDev::read_bulk is one read per
/// block, so count how many `read` calls land inside the data range: a read of
/// N bytes spanning K blocks must not touch more than K blocks, and the
/// span-covered request must be issued as one bulk call.
struct BulkCountDev { inner: MemDev, read_calls: std::cell::Cell<usize>, read_bulk_calls: std::cell::Cell<usize> }
impl BlockDev for BulkCountDev {
    fn blocks(&self) -> usize { self.inner.blocks() }
    fn read(&mut self, blk: usize, out: &mut [u8; BLOCK]) -> bool {
        self.read_calls.set(self.read_calls.get() + 1);
        self.inner.read(blk, out)
    }
    fn write(&mut self, blk: usize, data: &[u8; BLOCK]) -> bool { self.inner.write(blk, data) }
    fn read_bulk(&mut self, blk: usize, out: &mut [u8]) -> bool {
        self.read_bulk_calls.set(self.read_bulk_calls.get() + 1);
        self.inner.read_bulk(blk, out)
    }
}

#[test]
fn content_store_read_coalesces_bulk_requests() {
    let layout = Layout::compute(2048, 64, 1024).unwrap();
    let mut inner = MemDev::new(2048);
    assert!(layout.write(&mut inner));
    let cs = ContentStore::new(&layout);
    assert!(cs.format(&mut inner));
    let data: Vec<u8> = (0..20000u32).map(|i| (i % 251) as u8).collect();
    let h = content_hash(&data);
    assert!(cs.put(&mut inner, h, &data).is_ok());
    let mut dev = BulkCountDev { inner, read_calls: std::cell::Cell::new(0), read_bulk_calls: std::cell::Cell::new(0) };
    // Load the cached index once.
    let mut out = vec![0u8; 20000];
    dev.read_bulk_calls.set(0); dev.read_calls.set(0);
    assert_eq!(cs.read(&mut dev, h, 123, &mut out[..896]), Ok(896));
    // A misaligned 896-byte read spans 2-3 blocks: no single-block read
    // requests for the data, and the whole span is one bulk call.
    assert_eq!(dev.read_calls.get(), 0, "misaligned read used single-block reads: {}", dev.read_calls.get());
    // Index cache may already be loaded; the data span must be one bulk call.
    assert!(dev.read_bulk_calls.get() <= 2, "too many bulk calls: {}", dev.read_bulk_calls.get());
    assert_eq!(&out[..123], &data[123..246]);
    // Large aligned read: bytes must be exact.
    let mut big = vec![0u8; 8192];
    assert_eq!(cs.read(&mut dev, h, 0, &mut big), Ok(8192));
    assert_eq!(&big[..], &data[..8192]);
}

/// Issue #24: an aligned 64 KiB read (the linuxserver/vfsd chunk) must be a
/// single `read_bulk` request that writes directly into `out` (no 32 KiB
/// chunking, no scratch buffer) and return the exact bytes.
#[test]
fn content_store_read_large_aligned_is_single_bulk() {
    let layout = Layout::compute(2048, 64, 1024).unwrap();
    let mut inner = MemDev::new(2048);
    assert!(layout.write(&mut inner));
    let cs = ContentStore::new(&layout);
    assert!(cs.format(&mut inner));
    let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let h = content_hash(&data);
    assert!(cs.put(&mut inner, h, &data).is_ok());
    let mut dev = BulkCountDev { inner, read_calls: std::cell::Cell::new(0), read_bulk_calls: std::cell::Cell::new(0) };
    // Warm the index cache, then read a 64 KiB aligned chunk.
    let mut warm = [0u8; 512];
    assert_eq!(cs.read(&mut dev, h, 0, &mut warm), Ok(512));
    dev.read_bulk_calls.set(0); dev.read_calls.set(0);
    let mut out = vec![0u8; 64 * 1024];
    assert_eq!(cs.read(&mut dev, h, 1024, &mut out), Ok(64 * 1024));
    assert_eq!(dev.read_bulk_calls.get(), 1, "64 KiB aligned read must be one bulk request");
    assert_eq!(dev.read_calls.get(), 0);
    assert_eq!(&out[..], &data[1024..1024 + 64 * 1024]);
    // Misaligned large read: 2 KiB realign + 1 aligned bulk (<= 3 bulk calls).
    dev.read_bulk_calls.set(0);
    let mut mis = vec![0u8; 64 * 1024];
    assert_eq!(cs.read(&mut dev, h, 123, &mut mis), Ok(64 * 1024));
    assert!(dev.read_bulk_calls.get() <= 3, "misaligned 64 KiB read used {} bulk calls", dev.read_bulk_calls.get());
    assert_eq!(&mis[..], &data[123..123 + 64 * 1024]);
}

#[test]
fn content_store_caches_index_across_reads() {
    let layout = Layout::compute(2048, 64, 1024).unwrap();
    let mut inner = MemDev::new(2048);
    assert!(layout.write(&mut inner));
    let cs = ContentStore::new(&layout);
    assert!(cs.format(&mut inner));
    let data: Vec<u8> = (0..9000u32).map(|i| (i % 251) as u8).collect();
    let h = content_hash(&data);
    assert!(cs.put(&mut inner, h, &data).is_ok());
    let mut dev = CountDev { inner, reads: std::cell::Cell::new(0) };
    // First small read: load the 16-block index once (the default BlockDev
    // read_bulk falls back to one read per block; virtio-blk does it in one
    // request) + one data block.
    let mut out = [0u8; 16];
    assert_eq!(cs.read(&mut dev, h, 0, &mut out), Ok(16));
    let first = dev.reads.get();
    assert!(first <= 17, "first read did {} block reads (expected <= 17)", first);
    // Subsequent reads must hit the cached index: one block read each (data).
    for _ in 0..10 {
        assert_eq!(cs.read(&mut dev, h, 100, &mut out), Ok(16));
    }
    let after = dev.reads.get();
    assert!(after - first <= 10, "cached reads did {} extra block reads (expected <= 10)", after - first);
    // Missing hash lookup also uses the cache (1 index load max, then 0 reads).
    let before_miss = dev.reads.get();
    assert_eq!(cs.read(&mut dev, 0xdead, 0, &mut out), Err(E_NOENT));
    assert!(dev.reads.get() - before_miss <= 1);
    // Mutation (gc/put) invalidates the cache so new data is visible.
    assert!(cs.gc(&mut dev, &[]).is_ok());
    assert_eq!(cs.len(&mut dev, h), None);
}
