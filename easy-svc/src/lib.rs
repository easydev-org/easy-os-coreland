//! easy-svc — shared user-space service framework for easyos seL4-ABI servers.
//!
//! Everything every core server (and every compatibility layer: unixulator,
//! darwulator, andrulator, cube) shares and must not duplicate:
//!
//!   * [`caps`]     — slot allocation + object creation over seL4 `Untyped_Retype`/`CNode_*`;
//!   * [`ipc`]      — message helpers over `easyrt` (Call/ReplyRecv/extra caps);
//!   * [`session`]  — the per-client `Session`/`Server` loop and reply envelope;
//!   * [`startup`]  — the startup-page convention (argv/env/cap slots);
//!   * [`fs`]       — the single VFS/FsSession wire protocol used by all fs servers;
//!   * [`proto`]    — well-known interface constants and reply encoding.
//!
//! `no_std`, built only on the seL4 ABI exposed by `easyrt`.

#![no_std]
#![allow(unsafe_code)]

pub mod service;
pub mod meta;

pub mod caps;
pub mod ipc;
pub mod session;
pub mod startup;
pub mod fs;
pub mod fsd;

pub use easyrt as rt;
pub use session::{Action, Reply, Request, Server};

/// Service-layer errno values (distinct from seL4 `Error`).
pub mod errno {
    pub const OK: u32 = 0;
    pub const ENOENT: u32 = 2;
    pub const EIO: u32 = 5;
    pub const EACCES: u32 = 13;
    pub const EBUSY: u32 = 16;
    pub const ENOTDIR: u32 = 20;
    pub const EISDIR: u32 = 21;
    pub const EINVAL: u32 = 22;
    pub const ENOSPC: u32 = 28;
    pub const EROFS: u32 = 30;
    pub const ENOSYS: u32 = 38;
    pub const ENAMETOOLONG: u32 = 36;
    pub const ELOOP: u32 = 40;
    pub const EEXIST: u32 = 17;
    pub const ENOTEMPTY: u32 = 39;
    pub const EXDEV: u32 = 18;
    pub const EFBIG: u32 = 27;
}

/// Well-known constants and reply envelope shared by all servers and clients.
pub mod proto {
    pub const REPLY_ERR: u64 = 1 << 63;
    pub const REPLY_VALUE_MASK: u64 = !REPLY_ERR;
    pub const STAT_DIR: u64 = 1 << 62;
    pub const STAT_KIND_SHIFT: u32 = 60;

    /// Well-known interface kinds (manifest `iface`).
    pub const IF_PAGE_RW: u16 = 1;
    pub const IF_FS_OPEN: u16 = 2;
    pub const IF_BLK_REQ: u16 = 3;
    pub const IF_NET_REQ: u16 = 4;
    pub const IF_CONSOLE: u16 = 5;
    pub const IF_TIMER: u16 = 6;
    pub const IF_NAME: u16 = 7;
    pub const IF_DISPLAY: u16 = 8;
    /// Display buffer manager (displayd) interface.
    pub const IF_DISPLAY_MGR: u16 = 14;
    pub const IF_INPUT: u16 = 9;
    pub const IF_RNG: u16 = 10;
    pub const IF_NOTIFY: u16 = 11;
    /// Boot interface kinds placed by init in the root task's startup page.
    pub const IF_INIT_CTL: u16 = 12;
    pub const IF_ZONE_ADMIN: u16 = 13;
}

/// Service manifest (archive of ELF images + launch descriptors) consumed by
/// `init`. This is the single boot-config format; the old userland `manifest`
/// crate and cube zone fragments should produce it.
///
/// Layout (little-endian, u64 words unless noted):
///   magic  = "EASYSVM1"
///   count  = number of services
///   count * { name[32] | flags u32 | entry u64 | size u32 | offset u32 | argc u32 | argv_off u32 }
///   strings (NUL-separated argv), images (offset relative to blob start)
pub mod manifest {
    pub const MAGIC: u64 = u64::from_le_bytes(*b"EASYSVM1");
    pub const FLAG_PERSIST: u32 = 1 << 0;
    // Re-export the declarative service-declaration cap flags (single source).
    pub use crate::service::{CAP_OWN_EP, CAP_OWN_REPLY, CAP_IF_KIND, CAP_DEV_UNTYPED, CAP_ALLOC_FRAME};
    pub const HEADER_WORDS: usize = 2;
    pub const ENTRY_WORDS: usize = 6; // 48 bytes per record
    /// Record layout (48 bytes, little-endian):
    ///   u32 name_off, u32 name_len, u32 flags, u32 argc,
    ///   u64 entry, u32 img_off, u32 img_len, u32 argv_off,
    ///   u32 cap_off, u32 cap_n, u32 reserved[2]
    pub const RECORD_BYTES: usize = 48;

    /// Pack a manifest into `out`; returns its total length or None if too big.
    /// `caps` are the manifest cap words (init slots, CAP_DEV_UNTYPED(n),
    /// CAP_ALLOC_FRAME(bits)). `argv_list` strings are NUL-free.
    pub fn build(out: &mut [u8], services: &[(&[u8], u32, u64, &[u8], &[u64])]) -> Option<usize> {
        // Avoid alloc: duplicate loop for the 5-tuple form by delegating with a
        // fixed-size stack array (MAX_SERVICES = 64).
        let mut v: [(&[u8], u32, u64, &[u8], &[u64], u32); 64] =
            [(&[], 0, 0, &[], &[], 0); 64];
        if services.len() > 64 { return None; }
        for i in 0..services.len() {
            let s = services[i];
            v[i] = (s.0, s.1, s.2, s.3, s.4, 0);
        }
        build_full(out, &v[..services.len()])
    }
    /// Same as `build` with an extra per-service `provides` interface bitmask
    /// (bit k = service provides IF_* kind k) stored in reserved[0], so init can
    /// wire `CapDecl::Interface(k)` requirements from the manifest declarations.
    pub fn build_full(out: &mut [u8], services: &[(&[u8], u32, u64, &[u8], &[u64], u32)]) -> Option<usize> {
        let n = services.len();
        if out.len() < 16 + n * RECORD_BYTES { return None; }
        out[0..8].copy_from_slice(b"EASYSVM1");
        out[8..16].copy_from_slice(&(n as u64).to_le_bytes());
        // Reserve record table, then place names/argv/caps/images.
        let mut pos = 16 + n * RECORD_BYTES;
        let mut recs: [(u32, u32, u32, u32, u64, u32, u32, u32, u32, u32); 0] = [];
        let _ = &mut recs;
        for (i, (name, flags, entry, argv, caps, provides)) in services.iter().enumerate() {
            let base = 16 + i * RECORD_BYTES;
            let name_off = pos as u32;
            if pos + name.len() > out.len() { return None; }
            out[pos..pos + name.len()].copy_from_slice(name);
            pos += name.len();
            let argv_off = pos as u32;
            if pos + argv.len() > out.len() { return None; }
            out[pos..pos + argv.len()].copy_from_slice(argv);
            pos += argv.len();
            let cap_off = (pos + 7) & !7;
            if cap_off + caps.len() * 8 > out.len() { return None; }
            for b in &mut out[pos..cap_off] { *b = 0; }
            for (k, &c) in caps.iter().enumerate() {
                out[cap_off + k * 8..cap_off + k * 8 + 8].copy_from_slice(&c.to_le_bytes());
            }
            pos = cap_off + caps.len() * 8;
            let img_off = (pos + 7) & !7;
            if img_off > out.len() { return None; }
            for b in &mut out[pos..img_off] { *b = 0; }
            pos = img_off;
            // Caller copies the image bytes at `img_off` afterwards using the
            // returned descriptor; here img_len is 0 and must be patched by
            // `set_image`. Simpler: images are placed by the caller via
            // `place_image`.
            put32(out, base, name_off); put32(out, base + 4, name.len() as u32);
            put32(out, base + 8, *flags); put32(out, base + 12, 1);
            out[base + 16..base + 24].copy_from_slice(&entry.to_le_bytes());
            put32(out, base + 24, img_off as u32); put32(out, base + 28, 0);
            put32(out, base + 32, argv_off as u32); put32(out, base + 36, cap_off as u32);
            put32(out, base + 40, caps.len() as u32); put32(out, base + 44, *provides);
        }
        Some(pos)
    }
    /// Append an image blob for record `i`: sets (img_off, img_len) and returns
    /// the new end offset.
    pub fn place_image(out: &mut [u8], end: usize, i: usize, image: &[u8]) -> Option<usize> {
        if 16 + (i + 1) * RECORD_BYTES > out.len() { return None; }
        let off = (end + 7) & !7;
        if off + image.len() > out.len() { return None; }
        for b in &mut out[end..off] { *b = 0; }
        out[off..off + image.len()].copy_from_slice(image);
        let base = 16 + i * RECORD_BYTES;
        put32(out, base + 24, off as u32);
        put32(out, base + 28, image.len() as u32);
        Some(off + image.len())
    }
    fn put32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }

    /// Decoded service record (mirror of init's reader) for tests/tooling.
    pub fn decode(out: &[u8]) -> Option<(u32, u32, u64, u32, u32, u32, u32, u32, u32, u32)> {
        if out.len() < 16 + RECORD_BYTES || &out[0..8] != b"EASYSVM1" { return None; }
        let g32 = |o: usize| u32::from_le_bytes([out[o], out[o + 1], out[o + 2], out[o + 3]]);
        let entry = u64::from_le_bytes([out[32], out[33], out[34], out[35], out[36], out[37], out[38], out[39]]);
        Some((g32(16), g32(20), entry, g32(40), g32(44), g32(48), g32(52), g32(56), g32(60), g32(64)))
    }
}

pub mod loader {
    /// VA where `init` maps the boot payload Frame caps (manifest/archive);
    /// frames are mapped consecutively, one page each, read-only.
    #[cfg(target_arch = "riscv64")]
    pub const PAYLOAD_VA: u64 = 0x24_0000_0000;
    #[cfg(not(target_arch = "riscv64"))]
    pub const PAYLOAD_VA: u64 = 0x88_0000_0000;
    /// Static-PIE user image load base: 2 MiB aligned, so the whole image can
    /// live in a single large frame mapped with one `Page_Map`.
    #[cfg(target_arch = "riscv64")]
    pub const IMAGE_BASE: u64 = 0x20_0000_0000;
    #[cfg(not(target_arch = "riscv64"))]
    pub const IMAGE_BASE: u64 = 0x80_0000_0000;
    pub const IMAGE_SIZE: u64 = 0x20_0000; // 2 MiB
    pub const STACK_BASE: u64 = IMAGE_BASE + IMAGE_SIZE;
    pub const STACK_SIZE: u64 = 0x20_0000;
    pub const STARTUP_BASE: u64 = IMAGE_BASE + IMAGE_SIZE + STACK_SIZE;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_envelope_roundtrip() {
        let ok = Reply::ok(1234);
        assert!(!ok.is_err());
        assert_eq!(ok.value(), 1234);
        let err = Reply::err(errno::ENOENT);
        assert!(err.is_err());
        assert_eq!(err.errno(), errno::ENOENT);
    }

    #[test]
    fn stat_word_roundtrip() {
        let w = fs::stat_word(1, 4096);
        assert_eq!(fs::decode_stat(w), (1, 4096));
        let w = fs::stat_word(0, 77);
        assert_eq!(fs::decode_stat(w), (0, 77));
    }

    #[test]
    fn manifest_build_and_decode() {
        let mut buf = [0u8; 4096];
        let caps = [16u64, 17, startup::CAP_DEV_UNTYPED | 2, startup::CAP_ALLOC_FRAME | 21];
        let mut end = manifest::build(&mut buf, &[
            (b"init", 0, 0x8000000000, b"arg0\0", &caps),
            (b"virtio-blk", manifest::FLAG_PERSIST, 0x8000001000, b"", &[]),
        ]).unwrap();
        let img = b"\x7fELF-test-image";
        end = manifest::place_image(&mut buf, end, 0, img).unwrap();
        let (name_off, name_len, entry, img_off, img_len, argv_off, cap_off, cap_n, ..) = manifest::decode(&buf).unwrap();
        assert_eq!(&buf[name_off as usize..name_off as usize + name_len as usize], b"init");
        assert_eq!(entry, 0x8000000000);
        assert_eq!(&buf[img_off as usize..img_off as usize + img_len as usize], img);
        assert_eq!(cap_n, 4);
        let c0 = u64::from_le_bytes(buf[cap_off as usize..cap_off as usize + 8].try_into().unwrap());
        let c2 = u64::from_le_bytes(buf[cap_off as usize + 16..cap_off as usize + 24].try_into().unwrap());
        assert_eq!(c0, 16);
        assert_eq!(c2, startup::CAP_DEV_UNTYPED | 2);
        let _ = argv_off;
        // second record name is at offset 16 + 48
        let b1 = 16 + manifest::RECORD_BYTES;
        let n1o = u32::from_le_bytes(buf[b1..b1 + 4].try_into().unwrap()) as usize;
        let n1l = u32::from_le_bytes(buf[b1 + 4..b1 + 8].try_into().unwrap()) as usize;
        assert_eq!(&buf[n1o..n1o + n1l], b"virtio-blk");
        // too small buffer is rejected
        let mut tiny = [0u8; 8];
        assert!(manifest::build(&mut tiny, &[(b"x", 0, 0, b"", &[])]).is_none());
        let _ = &mut end;
    }

    #[test]
    fn startup_page_build_and_parse() {
        // Build into a stack page; parsing reads STARTUP_VA, so only test build
        // layout and header fields directly.
        let mut page = [0u8; 4096];
        let slots = [16u64, 17, 18];
        assert!(startup::build(&mut page, &[b"svc", b"--x"], &[b"A=1"], &slots));
        assert_eq!(u64::from_le_bytes(page[0..8].try_into().unwrap()), startup::STARTUP_MAGIC);
        assert_eq!(u64::from_le_bytes(page[8..16].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(page[16..24].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(page[24..32].try_into().unwrap()), 3);
        // argv[0] entry -> offset into blob, len 3.
        let off = u32::from_le_bytes(page[32..36].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(page[36..40].try_into().unwrap()) as usize;
        assert_eq!(&page[off..off + len], b"svc");
        // cap slots follow 3 * (argv+env) entries of 8 bytes.
        let cap_off = 32 + 3 * 8;
        assert_eq!(u64::from_le_bytes(page[cap_off..cap_off + 8].try_into().unwrap()), 16);
        assert_eq!(u64::from_le_bytes(page[cap_off + 16..cap_off + 24].try_into().unwrap()), 18);
    }
}
