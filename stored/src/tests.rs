extern crate std;
use super::*;

/// Host-test memory block device.
pub struct Disk {
    base: *mut u8,
    blocks: usize,
    dirty: bool,
}
impl Disk {
    pub unsafe fn new(base: *mut u8, bytes: usize) -> Disk {
        Disk { base, blocks: bytes / BLOCK, dirty: false }
    }
}
impl BlockDev for Disk {
    fn blocks(&self) -> usize { self.blocks }
    fn read(&mut self, blk: usize, out: &mut [u8; BLOCK]) -> bool {
        if blk >= self.blocks { return false; }
        unsafe { core::ptr::copy_nonoverlapping(self.base.add(blk * BLOCK), out.as_mut_ptr(), BLOCK); }
        true
    }
    fn write(&mut self, blk: usize, data: &[u8; BLOCK]) -> bool {
        if blk >= self.blocks { return false; }
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(blk * BLOCK), BLOCK); }
        self.dirty = true;
        true
    }
}

#[test]
fn server_chunked_put_get_and_generation_switch() {
    // 1 MiB backing buffer (2048 blocks) is too small for the default
    // boot/store split; use 4 MiB.
    let mut backing = std::vec![0u8; 2 << 20];
    let mut disk = unsafe { Disk::new(backing.as_mut_ptr(), backing.len()) };
    let mut srv = unsafe { StoreServer::from_dev(&mut disk).unwrap() };
    let mut reply = [0u64; 120];

    // INFO: total blocks + free + count.
    let n = srv.dispatch(OP_INFO, &[], &mut reply);
    assert_eq!(n, 3);
    assert_eq!(reply[0], 4096);

    // Chunked PUT of 2000 bytes (2 chunks), then GET it back.
    let data: std::vec::Vec<u8> = (0..2000u32).map(|i| (i % 251) as u8).collect();
    let hash = content_hash(&data);
    let mut off = 0usize;
    let chunk = 448usize; // 56 words
    while off < data.len() {
        let n = (data.len() - off).min(chunk);
        let mut words = [0u64; 120];
        words[0] = hash; words[1] = off as u64; words[2] = data.len() as u64;
        let nw = (n + 7) / 8;
        words[3] = nw as u64;
        unsafe {
            let dst = (words.as_mut_ptr().add(4)) as *mut u8;
            for i in 0..n { *dst.add(i) = data[off + i]; }
        }
        srv.dispatch(OP_PUT, &words[..4 + nw], &mut reply);
        assert_eq!(reply[0], (off + n) as u64);
        off += chunk;
    }
    // GET in chunks.
    let mut out = std::vec![0u8; data.len()];
    let mut got = 0usize;
    while got < data.len() {
        let want = (data.len() - got).min(448);
        let words = [hash, got as u64, want as u64];
        srv.dispatch(OP_GET, &words, &mut reply);
        assert_eq!(reply[0], want as u64);
        unsafe {
            let src = (reply.as_ptr().add(1)) as *const u8;
            for i in 0..want { out[got + i] = *src.add(i); }
        }
        got += want;
    }
    assert_eq!(out, data);

    // LIST has 1 entry with our hash.
    srv.dispatch(OP_LIST, &[], &mut reply);
    assert_eq!(reply[0], 1);
    assert_eq!(reply[1], hash);

    // Stage generation 1 into slot 1 (inactive when no current), then switch.
    let m1 = b"EASYSVM2-gen1-staged";
    stage_chunks(&mut srv, 1, 1, m1, &mut reply);
    srv.dispatch(OP_GEN_SWITCH, &[1, 1, 0], &mut reply);
    assert_eq!(reply[0], 1);
    assert_eq!(reply[1], 1);
    let n = srv.dispatch(OP_GEN_CURRENT, &[], &mut reply);
    assert_eq!(n, 5);
    assert_eq!(reply[1], 1); // generation
    assert_eq!(reply[2], 1); // slot

    // Stage gen 2 into slot 0 and switch; current flips.
    let m2 = b"EASYSVM2-gen2-longer-payload";
    stage_chunks(&mut srv, 2, 0, m2, &mut reply);
    srv.dispatch(OP_GEN_SWITCH, &[2, 0, 0], &mut reply);
    srv.dispatch(OP_GEN_CURRENT, &[], &mut reply);
    assert_eq!(reply[1], 2);
    assert_eq!(reply[2], 0);
    // Read the active payload through GEN_READ.
    srv.dispatch(OP_GEN_READ, &[0, 64], &mut reply);
    assert_eq!(reply[0], m2.len() as u64);
    unsafe {
        let src = (reply.as_ptr().add(3)) as *const u8;
        let bytes = core::slice::from_raw_parts(src, m2.len());
        assert_eq!(bytes, m2);
    }
    // Rollback goes back to generation 1 (slot 1).
    srv.dispatch(OP_GEN_ROLLBACK, &[], &mut reply);
    assert_eq!(reply[0], 1);
    assert_eq!(reply[1], 1);
    assert_eq!(reply[2], 1);

    // GC keeping the blob hash keeps it (words = [n_keep, hash...]).
    let words = [1u64, hash];
    srv.dispatch(OP_GC, &words, &mut reply);
    assert_eq!(reply[0], 0);
    srv.dispatch(OP_LIST, &[], &mut reply);
    assert_eq!(reply[0], 1);
    // GC with an empty keep set drops the blob.
    let words = [0u64];
    srv.dispatch(OP_GC, &words, &mut reply);
    assert_eq!(reply[0], 1);
    srv.dispatch(OP_LIST, &[], &mut reply);
    assert_eq!(reply[0], 0);
}

fn stage_chunks(srv: &mut StoreServer, gen: u64, slot: u8, payload: &[u8], reply: &mut [u64; 120]) {
    let mut off = 0usize;
    while off < payload.len() {
        let n = (payload.len() - off).min(448);
        let mut words = [0u64; 120];
        words[0] = gen; words[1] = off as u64; words[2] = payload.len() as u64;
        words[3] = slot as u64;
        let nw = (n + 7) / 8;
        words[4] = nw as u64;
        unsafe {
            let dst = (words.as_mut_ptr().add(5)) as *mut u8;
            for i in 0..n { *dst.add(i) = payload[off + i]; }
        }
        srv.dispatch(OP_GEN_STAGE, &words[..5 + nw], reply);
        assert_eq!(reply[0], (off + n) as u64);
        off += n;
    }
}
