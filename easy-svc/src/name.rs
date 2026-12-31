//! Typed client for the shared `nameserver` (`IF_NAME`, interface kind 7).
//!
//! Protocol (word-based; see `nameserver/src/lib.rs`):
//! ```text
//! OP_REGISTER  (1): word0 = name hash, word1 = name len, word2 = cap slot -> 1
//! OP_RESOLVE   (2): word0 = name hash -> 1 (cap installed on bare metal)
//! OP_UNREGISTER(3): word0 = name hash -> 1
//! OP_LIST      (4): word0 = data VA, word1 = max entries -> count written
//! ```
//!
//! The name hash for a byte string is the shared [`name_hash`] (FNV-1a 64,
//! truncated to 32 bits to match the server's `u32` name hash).

use crate::errno;
use crate::session::Reply;
use easyrt::safe::Endpoint;

pub const OP_REGISTER: u32 = 1;
pub const OP_RESOLVE: u32 = 2;
pub const OP_UNREGISTER: u32 = 3;
pub const OP_LIST: u32 = 4;

/// FNV-1a 32-bit name hash used by the registry (matches `easy-svc` callers).
pub fn name_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Zone-qualified name hash: `zone::name` (POSIX gap 10.5: cross-zone
/// signal / SCM_RIGHTS resolution). A name registered in the root zone is
/// reachable from a zone only as `zone::name`; the zone manager declares the
/// cross-zone edge explicitly (see docs/zone.md).
pub fn zone_name_hash(zone: &[u8], name: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in zone {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h ^= b':' as u32;
    h = h.wrapping_mul(0x0100_0193);
    for &b in name {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Typed client over a `nameserver` request endpoint capability.
pub struct NameClient {
    ep: Endpoint,
}

impl NameClient {
    /// Wrap the endpoint granted for `IF_NAME`.
    pub fn new(ep: Endpoint) -> NameClient { NameClient { ep } }

    /// Borrow a nameserver endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<NameClient, u32> {
        Endpoint::borrow_slot(slot).map(NameClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = self.ep.call(op as u64, words);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Register `name` -> capability slot `cap_slot`.
    pub fn register(&self, name: &[u8], cap_slot: u64) -> Result<(), u32> {
        let h = name_hash(name) as u64;
        self.call(OP_REGISTER, &[h, name.len() as u64, cap_slot]).map(|_| ())
    }

    /// Register `name` in `zone` (`zone::name` cross-zone addressing, POSIX
    /// gap 10.5: the zone manager declares the edge; the registry stores the
    /// zone-qualified hash).
    pub fn register_in_zone(&self, zone: &[u8], name: &[u8], cap_slot: u64) -> Result<(), u32> {
        self.register_hash(zone_name_hash(zone, name), zone.len() + 1 + name.len(), cap_slot)
    }

    /// Resolve `name` in `zone` (`zone::name`).
    pub fn resolve_in_zone(&self, zone: &[u8], name: &[u8]) -> Result<bool, u32> {
        self.resolve_hash(zone_name_hash(zone, name))
    }

    /// Remove `name` in `zone` from the registry.
    pub fn unregister_in_zone(&self, zone: &[u8], name: &[u8]) -> Result<(), u32> {
        self.call(OP_UNREGISTER, &[zone_name_hash(zone, name) as u64]).map(|_| ())
    }

    /// Register a precomputed name hash.
    pub fn register_hash(&self, hash: u32, name_len: usize, cap_slot: u64) -> Result<(), u32> {
        self.call(OP_REGISTER, &[hash as u64, name_len as u64, cap_slot]).map(|_| ())
    }

    /// Resolve `name`; returns `true` when the entry exists (`ENOENT` otherwise).
    pub fn resolve(&self, name: &[u8]) -> Result<bool, u32> {
        self.resolve_hash(name_hash(name))
    }

    /// Resolve a precomputed hash.
    pub fn resolve_hash(&self, hash: u32) -> Result<bool, u32> {
        self.call(OP_RESOLVE, &[hash as u64]).map(|v| v != 0)
    }

    /// Remove `name` from the registry.
    pub fn unregister(&self, name: &[u8]) -> Result<(), u32> {
        self.call(OP_UNREGISTER, &[name_hash(name) as u64]).map(|_| ())
    }

    /// List registered name hashes into `buf` (a mapped Frame buffer; the
    /// list travels as an seL4 Frame capability because tasks have private
    /// VSpaces). Returns the number of hashes written at the start of
    /// `buf.bytes()` as little-endian `u64`s (up to `max`).
    pub fn list(&self, buf: &easyrt::safe::MappedFrame, max: usize) -> Result<usize, u32> {
        let cap = max.min(buf.len() / 8);
        if cap == 0 { return Ok(0); }
        let m = self.ep.call_with_caps(OP_LIST as u64, &[cap as u64], &[buf.frame_cap().slot()]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        Ok((r.value() as usize).min(cap))
    }

    /// Read hash `i` from a list buffer filled by [`list`](Self::list).
    pub fn listed_hash(buf: &easyrt::safe::MappedFrame, i: usize) -> u64 {
        let b = buf.bytes();
        let o = i * 8;
        if o + 8 > b.len() { return 0; }
        u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_hash_is_fnv1a_32() {
        // FNV-1a 32 reference vectors.
        assert_eq!(name_hash(b""), 0x811c_9dc5);
        assert_eq!(name_hash(b"a"), 0xe40c_292c);
        assert_eq!(name_hash(b"foobar"), 0xbf9c_f968);
        assert_eq!(name_hash(b"timer"), name_hash(b"timer"));
        assert_ne!(name_hash(b"timer"), name_hash(b"console"));
    }

    #[test]
    fn opcodes_stable() {
        assert_eq!((OP_REGISTER, OP_RESOLVE, OP_UNREGISTER, OP_LIST), (1, 2, 3, 4));
    }

    #[test]
    fn zone_qualified_names_are_distinct() {
        assert_eq!(zone_name_hash(b"zone-a", b"timer"), zone_name_hash(b"zone-a", b"timer"));
        assert_ne!(zone_name_hash(b"zone-a", b"timer"), zone_name_hash(b"zone-b", b"timer"));
        assert_ne!(zone_name_hash(b"zone-a", b"timer"), name_hash(b"timer"));
        // `zone::name` is the concatenation with a ':' separator.
        let mut full = b"zone-a:timer".to_vec();
        assert_eq!(zone_name_hash(b"zone-a", b"timer"), name_hash(&full));
        full.clear();
    }
}
