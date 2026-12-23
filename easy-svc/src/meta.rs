//! Static (const-computable) embedded service declaration.
//!
//! `ServiceDecl` is declarative data known at compile time; the manifest tool
//! reads it from each server ELF's `.easy_svc_meta` section (a fixed-format
//! byte blob). Because no runtime init code is needed, the record is complete
//! even in a stripped/static ELF and across all architectures.
//!
//! Section layout (little-endian):
//!   u64 magic = "EASYMET2" (LE)
//!   u64 flags
//!   u64 provides_mask          (bit k = provides IF_* kind k)
//!   u64 sc_budget, u64 sc_period, u64 priority, u64 restart
//!   u64 name_len,    name bytes    (padded to 8)
//!   u64 version_len, version bytes (padded to 8)
//!   u64 deps_len,    deps bytes    (padded to 8)
//!   u64 argv_len,    argv bytes    (padded to 8)
//!   u64 env_len,     env bytes     (padded to 8)
//!   u64 n_reqs,      n_reqs * u64 encoded CapDecl words

pub const META_MAGIC: u64 = u64::from_le_bytes(*b"EASYMET2");
pub const META_MAX: usize = 2048;

/// Encode into `out` at compile time (const fn). Returns the blob length.
const fn put64(out: &mut [u8], p: usize, v: u64) -> usize {
    if p + 8 <= out.len() {
        let b = v.to_le_bytes();
        let mut i = 0;
        while i < 8 { out[p + i] = b[i]; i += 1; }
    }
    p + 8
}

const fn put_bytes(out: &mut [u8], p: usize, b: &[u8]) -> usize {
    let p = put64(out, p, b.len() as u64);
    if p + b.len() <= out.len() {
        let mut i = 0;
        while i < b.len() { out[p + i] = b[i]; i += 1; }
    }
    (p + b.len() + 7) & !7
}

pub const fn encode_meta_full(
    out: &mut [u8], name: &[u8], flags: u32, argv: &[u8], env: &[u8],
    provides_mask: u32, version: &[u8], deps: &[u8],
    sc_budget: u64, sc_period: u64, priority: u8, restart: u8,
    reqs: &[u64], n: usize,
) -> usize {
    let mut p = 0usize;
    p = put64(out, p, META_MAGIC);
    p = put64(out, p, flags as u64);
    p = put64(out, p, provides_mask as u64);
    p = put64(out, p, sc_budget);
    p = put64(out, p, sc_period);
    p = put64(out, p, priority as u64);
    p = put64(out, p, restart as u64);
    p = put_bytes(out, p, name);
    p = put_bytes(out, p, version);
    p = put_bytes(out, p, deps);
    p = put_bytes(out, p, argv);
    p = put_bytes(out, p, env);
    p = put64(out, p, n as u64);
    let mut i = 0;
    while i < n {
        p = put64(out, p, reqs[i]);
        i += 1;
    }
    p
}

/// Const-evaluate a `ServiceDecl` into an `META_MAX`-byte blob.
pub const fn build_meta(d: &crate::service::ServiceDecl) -> ([u8; META_MAX], usize) {
    let mut buf = [0u8; META_MAX];
    let mut mask = 0u32;
    let mut i = 0usize;
    while i < d.provides.len() {
        let k = d.provides[i].kind as u32;
        if k < 32 { mask |= 1 << k; }
        i += 1;
    }
    let mut reqs = [0u64; 32];
    let n = d.cap_words_const(&mut reqs);
    let len = encode_meta_full(&mut buf, d.name, d.flags, d.argv, d.env, mask,
        d.version, d.deps, d.sc_budget, d.sc_period, d.priority, d.restart, &reqs, n);
    (buf, len)
}
