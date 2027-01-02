//! easy-svc — shared user-space service framework for easyos seL4-ABI servers.
//!
//! Everything every core server (and every compatibility layer: unixulator,
//! darwulator, andrulator, zone) shares and must not duplicate:
//!
//!   * [`caps`]     — slot allocation + object creation over seL4 `Untyped_Retype`/`CNode_*`;
//!   * [`ipc`]      — message helpers over `easyrt` (Call/ReplyRecv/extra caps);
//!   * [`session`]  — the per-client `Session`/`Server` loop and reply envelope;
//!   * [`startup`]  — the startup-page convention (argv/env/cap slots);
//!   * [`fs`]       — the single VFS/FsSession wire protocol used by all fs servers;
//!   * [`net`]      — the TCP terminal protocol between `netstack` and clients;
//!   * [`proto`]    — well-known interface constants and reply encoding.
//!
//! `no_std`, built only on the seL4 ABI exposed by `easyrt`.

#![no_std]
#![allow(unsafe_code)]

pub mod service;
pub mod meta;

pub mod caps;
pub mod ipc;
pub mod zone;
pub mod reconfig;
pub mod futex;
pub mod input;
pub mod log;
pub mod filemap;
pub mod session;
pub mod startup;
pub mod fs;
pub mod fsd;
pub mod net;
pub mod display;
pub mod gpu;
pub mod platform;
pub mod acpi;
pub mod rng;
pub mod name;
pub mod store;
pub mod memmgr;
pub mod timer;
pub mod unixsock;
pub mod signal;
pub mod initctl;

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
    pub const EAGAIN: u32 = 11;
    pub const ETIMEDOUT: u32 = 110;
    pub const EPERM: u32 = 1;
    pub const EPIPE: u32 = 32;
    pub const ECONNRESET: u32 = 104;
    pub const ENOMEM: u32 = 12;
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
    /// Persistent content-addressed store + boot generation manager.
    pub const IF_STORE: u16 = 15;
    /// Audio output stream server (virtio-snd).
    pub const IF_AUDIO: u16 = 16;
    /// Memory balloon control server (virtio-balloon).
    pub const IF_BALLOON: u16 = 17;
    /// Raw Ethernet frame device server (virtio-net).
    pub const IF_NET_DEV: u16 = 18;
    /// Host/guest socket device server (virtio-vsock).
    pub const IF_VSOCK: u16 = 19;
    /// Character serial port server (virtio-serial).
    pub const IF_SERIAL: u16 = 20;
    /// Dynamic memory manager (coreland `memmgr`): hands out child RAM
    /// untyped capabilities carved from a shared pool on request.
    pub const IF_MEMMGR: u16 = 21;
    /// Platform mechanism service (device inventory / discovery).
    pub const IF_PLATFORM_IF: u16 = 22;
    /// AF_UNIX socketpair + SCM_RIGHTS daemon (`unixd`, POSIX gap 10.5).
    pub const IF_AF_UNIX: u16 = 25;
    /// Userland Wayland compositor policy server (provides).
    pub const IF_COMPOSITOR: u16 = 26;
    /// Configuration re-evaluation service (reconfigured): a lator-side
    /// `configuration.ncl` evaluator exposed over the service protocol.
    pub const IF_RECONFIG: u16 = 27;

    /// seL4_FaultType tag values (MCS): Null=0, CapFault=1, UnknownSyscall=2,
    /// UserException=3, Timeout=5, VMFault=6. A `TCB_SetTimeoutEndpoint`
    /// fault arrives as an IPC whose label is `FAULT_TIMEOUT`.
    pub const FAULT_TIMEOUT: u64 = 5;
}

/// Service manifest (archive of ELF images + launch descriptors) consumed by
/// `init`. This is the single boot-config format; the old userland `manifest`
/// crate and zone fragments should produce it.
///
/// Layout (little-endian, u64 words unless noted):
///   magic  = "EASYSVM3" (the single current format; v1/v2 are retired)
///   count  = number of services
///   count * 128-byte record (see `RECORD_BYTES_V3`)
pub mod manifest {
    pub const MAGIC: u64 = u64::from_le_bytes(*b"EASYSVM3");
    pub const FLAG_PERSIST: u32 = 1 << 0;
    // Re-export the declarative service-declaration cap flags (single source).
    pub use crate::service::{CAP_OWN_EP, CAP_OWN_REPLY, CAP_IF_KIND, CAP_IF_OPTIONAL, CAP_DEV_BASE, CAP_DEV_VIRTIO, CAP_ALLOC_FRAME, CAP_UNTYPED, CAP_DMA_UNTYPED, CAP_IO_SPACE};
    pub const HEADER_WORDS: usize = 2;
    /// The single current record: 128 bytes. Layout (little-endian):
    ///   u32 name_off, u32 name_len, u32 flags, u32 argc,
    ///   u64 entry, u32 img_off, u32 img_len, u32 argv_off,
    ///   u32 cap_off, u32 cap_n, u32 provides,
    ///   u32 ver_off, u32 ver_len, u32 deps_off, u32 deps_len,
    ///   u64 sc_budget, u64 sc_period, u32 priority, u32 restart,
    ///   u64 image_hash, u32 env_off, u32 env_len,
    ///   u64 image_len (full 64-bit), u64 rootfs_hash, u64 rootfs_len.
    /// A disk rootfs is a content-store blob (not embedded in the service
    /// ELF); services read it through the store.
    pub const RECORD_BYTES_V3: usize = 128;
    // Header word 3 (bytes 24..32): u32 boot flags, u32 reserved.
    /// On boot, activate the staged next generation (A/B switch demo).
    pub const PFLAG_SWITCH: u32 = 1 << 1;

    /// Set the boot flags in the manifest header (word 3).
    pub fn set_boot_flags(out: &mut [u8], flags: u32) {
        if out.len() < HEADER_BYTES { return; }
        out[24..28].copy_from_slice(&flags.to_le_bytes());
        out[28..32].copy_from_slice(&0u32.to_le_bytes());
    }
    pub fn boot_flags(out: &[u8]) -> u32 {
        if out.len() < HEADER_BYTES || &out[0..8] != b"EASYSVM3" { return 0; }
        u32::from_le_bytes([out[24], out[25], out[26], out[27]])
    }

    /// Per-service build input for `build_v3`.
    #[derive(Clone, Copy)]
    pub struct ServiceSpec<'a> {
        pub name: &'a [u8],
        pub version: &'a [u8],
        pub deps: &'a [u8],
        pub flags: u32,
        pub entry: u64,
        pub argv: &'a [u8],
        pub env: &'a [u8],
        pub caps: &'a [u64],
        pub provides: u32,
        pub sc_budget: u64,
        pub sc_period: u64,
        pub priority: u8,
        pub restart: u8,
        /// Content hash of the ELF image (0 if absent).
        pub image_hash: u64,
        /// ELF image byte length (the image bytes live in the content store
        /// keyed by `image_hash`, not in the manifest). 64-bit in v3.
        pub image_len: u64,
        /// Optional rootfs blob (content-store hash + byte length) served by
        /// this service through the store server; 0 = none.
        pub rootfs_hash: u64,
        pub rootfs_len: u64,
    }

    /// Decoded record for init / tools.
    #[derive(Clone, Copy)]
    pub struct ServiceRecord {
        pub name_off: u32, pub name_len: u32, pub flags: u32, pub argc: u32,
        pub entry: u64, pub img_off: u32, pub img_len: u32, pub argv_off: u32,
        pub cap_off: u32, pub cap_n: u32, pub provides: u32,
        pub ver_off: u32, pub ver_len: u32, pub deps_off: u32, pub deps_len: u32,
        pub sc_budget: u64, pub sc_period: u64, pub priority: u8, pub restart: u8,
        pub image_hash: u64,
        pub env_off: u32, pub env_len: u32,
        pub image_len: u64,
        pub rootfs_hash: u64,
        pub rootfs_len: u64,
    }

    /// Encode the manifest header: magic, service count, and a top-level
    /// generation id (u64) after the count. Returns 32 (header bytes).
    pub const HEADER_BYTES: usize = 32;

    fn put32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }

    /// Pack a v3 manifest (128-byte records, u64 image_len + rootfs blob).
    pub fn build_v3(out: &mut [u8], services: &[ServiceSpec], generation: u64) -> Option<usize> {
        let n = services.len();
        let base_off = HEADER_BYTES;
        if out.len() < base_off + n * RECORD_BYTES_V3 { return None; }
        out[0..8].copy_from_slice(b"EASYSVM3");
        out[8..16].copy_from_slice(&(n as u64).to_le_bytes());
        out[16..24].copy_from_slice(&generation.to_le_bytes());
        out[24..32].copy_from_slice(&0u64.to_le_bytes());
        let mut pos = base_off + n * RECORD_BYTES_V3;
        for i in 0..n {
            let s = &services[i];
            let b = base_off + i * RECORD_BYTES_V3;
            let name_off = pos as u32;
            if pos + s.name.len() > out.len() { return None; }
            out[pos..pos + s.name.len()].copy_from_slice(s.name);
            pos += s.name.len();
            let ver_off = pos as u32;
            if pos + s.version.len() > out.len() { return None; }
            out[pos..pos + s.version.len()].copy_from_slice(s.version);
            pos += s.version.len();
            let deps_off = pos as u32;
            if pos + s.deps.len() > out.len() { return None; }
            out[pos..pos + s.deps.len()].copy_from_slice(s.deps);
            pos += s.deps.len();
            let argv_off = pos as u32;
            if pos + s.argv.len() > out.len() { return None; }
            out[pos..pos + s.argv.len()].copy_from_slice(s.argv);
            pos += s.argv.len();
            let env_off = pos as u32;
            if pos + s.env.len() > out.len() { return None; }
            out[pos..pos + s.env.len()].copy_from_slice(s.env);
            pos += s.env.len();
            let cap_off = (pos + 7) & !7;
            if cap_off + s.caps.len() * 8 > out.len() { return None; }
            for b2 in &mut out[pos..cap_off] { *b2 = 0; }
            for (k, &c) in s.caps.iter().enumerate() {
                out[cap_off + k * 8..cap_off + k * 8 + 8].copy_from_slice(&c.to_le_bytes());
            }
            pos = cap_off + s.caps.len() * 8;
            let img_off = (pos + 7) & !7;
            if img_off > out.len() { return None; }
            for b2 in &mut out[pos..img_off] { *b2 = 0; }
            pos = img_off;
            put32(out, b, name_off); put32(out, b + 4, s.name.len() as u32);
            put32(out, b + 8, s.flags); put32(out, b + 12, 1);
            out[b + 16..b + 24].copy_from_slice(&s.entry.to_le_bytes());
            put32(out, b + 24, img_off as u32); put32(out, b + 28, s.image_len as u32);
            put32(out, b + 32, argv_off as u32); put32(out, b + 36, cap_off as u32);
            put32(out, b + 40, s.caps.len() as u32); put32(out, b + 44, s.provides);
            put32(out, b + 48, ver_off); put32(out, b + 52, s.version.len() as u32);
            put32(out, b + 56, deps_off); put32(out, b + 60, s.deps.len() as u32);
            out[b + 64..b + 72].copy_from_slice(&s.sc_budget.to_le_bytes());
            out[b + 72..b + 80].copy_from_slice(&s.sc_period.to_le_bytes());
            put32(out, b + 80, s.priority as u32); put32(out, b + 84, s.restart as u32);
            out[b + 88..b + 96].copy_from_slice(&s.image_hash.to_le_bytes());
            put32(out, b + 96, env_off); put32(out, b + 100, s.env.len() as u32);
            out[b + 104..b + 112].copy_from_slice(&s.image_len.to_le_bytes());
            out[b + 112..b + 120].copy_from_slice(&s.rootfs_hash.to_le_bytes());
            out[b + 120..b + 128].copy_from_slice(&s.rootfs_len.to_le_bytes());
        }
        Some(pos)
    }

    /// Decode record `i` of a v3 manifest.
    pub fn decode_v3(out: &[u8], i: usize) -> Option<ServiceRecord> {
        if out.len() < HEADER_BYTES || &out[0..8] != b"EASYSVM3" { return None; }
        let n = u64::from_le_bytes(out[8..16].try_into().unwrap()) as usize;
        if i >= n { return None; }
        let b = HEADER_BYTES + i * RECORD_BYTES_V3;
        if b + RECORD_BYTES_V3 > out.len() { return None; }
        let g32 = |o: usize| u32::from_le_bytes([out[o], out[o + 1], out[o + 2], out[o + 3]]);
        let g64 = |o: usize| u64::from_le_bytes(out[o..o + 8].try_into().unwrap());
        Some(ServiceRecord {
            name_off: g32(b), name_len: g32(b + 4), flags: g32(b + 8), argc: g32(b + 12),
            entry: g64(b + 16), img_off: g32(b + 24), img_len: g32(b + 28), argv_off: g32(b + 32),
            cap_off: g32(b + 36), cap_n: g32(b + 40), provides: g32(b + 44),
            ver_off: g32(b + 48), ver_len: g32(b + 52), deps_off: g32(b + 56), deps_len: g32(b + 60),
            sc_budget: g64(b + 64), sc_period: g64(b + 72),
            priority: g32(b + 80) as u8, restart: g32(b + 84) as u8,
            image_hash: g64(b + 88),
            env_off: g32(b + 96), env_len: g32(b + 100),
            image_len: g64(b + 104),
            rootfs_hash: g64(b + 112),
            rootfs_len: g64(b + 120),
        })
    }

    /// Append an image for record `i`; sets img_off/img_len and returns the new
    /// end offset.
    pub fn place_image(out: &mut [u8], end: usize, i: usize, image: &[u8]) -> Option<usize> {
        if out.len() < HEADER_BYTES || &out[0..8] != b"EASYSVM3" { return None; }
        let (hdr, rb) = (HEADER_BYTES, RECORD_BYTES_V3);
        if hdr + (i + 1) * rb > out.len() { return None; }
        let off = (end + 7) & !7;
        if off + image.len() > out.len() { return None; }
        for b in &mut out[end..off] { *b = 0; }
        out[off..off + image.len()].copy_from_slice(image);
        let base = hdr + i * rb;
        put32(out, base + 24, off as u32);
        put32(out, base + 28, image.len() as u32);
        Some(off + image.len())
    }

    /// Generation id of the manifest.
    pub fn generation(out: &[u8]) -> u64 {
        if out.len() < HEADER_BYTES || &out[0..8] != b"EASYSVM3" { return 0; }
        u64::from_le_bytes(out[16..24].try_into().unwrap())
    }

}

pub mod loader {
    /// Static-PIE user image load base: 2 MiB aligned, mapped in 2 MiB large
    /// frames from the boot untyped as `Page_Map`s (as many as the ELF needs).
    #[cfg(target_arch = "riscv64")]
    pub const IMAGE_BASE: u64 = 0x20_0000_0000;
    #[cfg(not(target_arch = "riscv64"))]
    pub const IMAGE_BASE: u64 = 0x80_0000_0000;
    /// Large-page frame size used for service images. `init` maps only the
    /// 2 MiB frames the ELF's PT_LOAD segments actually need (no fixed image
    /// size cap); the stack sits in a fixed high slot well above any image so
    /// an arbitrarily large service ELF (e.g. with an embedded rootfs) fits.
    pub const IMAGE_FRAME_SIZE: u64 = 0x20_0000; // 2 MiB
    /// Maximum number of 2 MiB image frames a single service image may span.
    pub const IMAGE_MAX_FRAMES: usize = 512; // 1 GiB
    /// Absolute VA of the child stack (fixed, independent of image size).
    #[cfg(target_arch = "riscv64")]
    pub const STACK_BASE: u64 = 0x3E_0000_0000;
    #[cfg(not(target_arch = "riscv64"))]
    pub const STACK_BASE: u64 = 0x4000_0000_0000;
    pub const STACK_SIZE: u64 = 0x20_0000;
    pub const STARTUP_BASE: u64 = IMAGE_BASE;
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate alloc;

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
    fn manifest_v3_roundtrip() {
        let mut buf = [0u8; 8192];
        let caps = [service::CAP_OWN_EP, service::CAP_ALLOC_FRAME | 21];
        let specs = [
            manifest::ServiceSpec {
                name: b"virtio-gpu", version: b"0.1.0", deps: b"", flags: 0,
                entry: 0x80_0000_1000, argv: b"", env: b"A=1\0", caps: &caps, provides: 0x100,
                sc_budget: 100, sc_period: 100, priority: 200, restart: service::RESTART_ALWAYS,
                image_hash: 0xdead_beef_cafe_1234, image_len: 9, rootfs_hash: 0, rootfs_len: 0,
            },
            manifest::ServiceSpec {
                name: b"displayd", version: b"0.2.0", deps: b"virtio-gpu", flags: manifest::FLAG_PERSIST,
                entry: 0x80_0000_2000, argv: b"--x\0", env: b"B=2\0", caps: &caps[..1], provides: 0x4100,
                sc_budget: 50, sc_period: 100, priority: 150, restart: service::RESTART_ON_FAULT,
                image_hash: 0x1111, image_len: 10, rootfs_hash: 0, rootfs_len: 0,
            },
        ];
        let mut end = manifest::build_v3(&mut buf, &specs, 7).unwrap();
        end = manifest::place_image(&mut buf, end, 0, b"\x7fELFgpu").unwrap();
        end = manifest::place_image(&mut buf, end, 1, b"\x7fELFdisp").unwrap();
        assert_eq!(&buf[0..8], b"EASYSVM3");
        assert_eq!(manifest::generation(&buf), 7);
        let r0 = manifest::decode_v3(&buf, 0).unwrap();
        assert_eq!(&buf[r0.name_off as usize..r0.name_off as usize + r0.name_len as usize], b"virtio-gpu");
        assert_eq!(&buf[r0.ver_off as usize..r0.ver_off as usize + r0.ver_len as usize], b"0.1.0");
        assert_eq!(r0.provides, 0x100);
        assert_eq!(r0.priority, 200);
        assert_eq!(r0.restart, service::RESTART_ALWAYS);
        assert_eq!(r0.image_hash, 0xdead_beef_cafe_1234);
        assert_eq!(&buf[r0.env_off as usize..r0.env_off as usize + r0.env_len as usize], b"A=1\0");
        assert_eq!(&buf[r0.img_off as usize..r0.img_off as usize + r0.img_len as usize], b"\x7fELFgpu");
        let r1 = manifest::decode_v3(&buf, 1).unwrap();
        assert_eq!(&buf[r1.deps_off as usize..r1.deps_off as usize + r1.deps_len as usize], b"virtio-gpu");
        assert_eq!(r1.flags, manifest::FLAG_PERSIST);
        assert_eq!(r1.sc_budget, 50);
        assert_eq!(r1.sc_period, 100);
        assert_eq!(&buf[r1.img_off as usize..r1.img_off as usize + r1.img_len as usize], b"\x7fELFdisp");
        assert!(manifest::decode_v3(&buf, 2).is_none());
        // A v2/v1 manifest is rejected (the old formats are retired).
        buf[0..8].copy_from_slice(b"EASYSVM2");
        assert!(manifest::decode_v3(&buf, 0).is_none());
        assert_eq!(manifest::generation(&buf), 0);
        let _ = end;
    }

    #[test]
    fn startup_page_many_caps() {
        // The startup page must advertise every granted cap (no 8-cap
        // truncation): a service declaring >8 requirements discovers all of
        // them through startup::cap_slot(i).
        let mut page = [0u8; 4096];
        let mut slots = [0u64; 12];
        for i in 0..12 { slots[i] = 16 + i as u64; }
        assert!(startup::build(&mut page, &[b"svc"], &[], &slots));
        assert_eq!(u64::from_le_bytes(page[24..32].try_into().unwrap()), 12);
        let cap_off = 32 + 8;
        for i in 0..12 {
            let v = u64::from_le_bytes(page[cap_off + i * 8..cap_off + i * 8 + 8].try_into().unwrap());
            assert_eq!(v, 16 + i as u64);
        }
        // Too many caps are rejected rather than silently truncated.
        let overflow = [1u64; startup::MAX_CAPS + 1];
        assert!(!startup::build(&mut page, &[b"svc"], &[], &overflow));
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

    struct MemLower { data: [u8; 32], len: usize, renamed: bool }
    impl fs::Lower for MemLower {
        fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
            if path == b"/" { Ok((fs::KIND_DIR, 0)) }
            else if path == b"/f" { Ok((fs::KIND_FILE, self.len as u64)) }
            else { Err(errno::ENOENT) }
        }
        fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
            if path != b"/f" { return Err(errno::ENOENT); }
            if off >= self.len { return Ok(0); }
            let n = core::cmp::min(out.len(), self.len - off);
            out[..n].copy_from_slice(&self.data[off..off + n]);
            Ok(n)
        }
        fn readlink(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(errno::EINVAL) }
        fn readdir(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Ok(0) }
        fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
            if path != b"/f" { return Err(errno::ENOENT); }
            let end = off + data.len();
            if end > self.data.len() { return Err(errno::ENOSPC); }
            self.data[off..end].copy_from_slice(data);
            if end > self.len { self.len = end; }
            Ok(data.len())
        }
        fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), u32> {
            if from == b"/f" && to == b"/g" { self.renamed = true; Ok(()) } else { Err(errno::ENOENT) }
        }
    }
    fn fsreq(op: u32, arg: u32, off: u64, len: usize) -> session::Request {
        let mut w = [0u64; ipc::MSG_WORDS];
        w[0] = arg as u64; w[1] = off; w[2] = len as u64;
        session::Request { op, arg, words: w, nwords: 3, caps: [0; 3], ncaps: 0, badge: 9, info: 0 }
    }

    #[test]
    fn fs_wire_read_at_write_rename() {
        use crate::fs::SESS_HDR;
        let mut b = MemLower { data: [0; 32], len: 0, renamed: false };
        let mut sess = fsd::FsSession::new();
        // WRITE at offset 4: MR0=len, MR1=off, data at SESS_HDR.
        let mut f = [0u8; SESS_HDR + 16];
        f[..2].copy_from_slice(b"/f");
        f[SESS_HDR..SESS_HDR + 4].copy_from_slice(b"abcd");
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_WRITE, 4, 4, f.len()), f.as_mut_ptr(), f.len()) };
        assert!(!r.is_err(), "write errno {}", r.errno());
        assert_eq!(r.value(), 4);
        assert_eq!(&b.data[4..8], b"abcd");
        // READ_AT: MR0=len, MR1=off.
        let mut f = [0u8; SESS_HDR + 16];
        f[..2].copy_from_slice(b"/f");
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_READ_AT, 3, 5, f.len()), f.as_mut_ptr(), f.len()) };
        assert_eq!(r.value(), 3);
        assert_eq!(&f[SESS_HDR..SESS_HDR + 3], b"bcd");
        // RENAME: dst path in the data area.
        let mut f = [0u8; SESS_HDR + 8];
        f[..2].copy_from_slice(b"/f");
        f[SESS_HDR..SESS_HDR + 3].copy_from_slice(b"/g\0");
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_RENAME, 0, 0, f.len()), f.as_mut_ptr(), f.len()) };
        assert!(!r.is_err());
        assert!(b.renamed);
    }

    /// A larger in-memory lower for the file-backed-mmap page test (8 KiB).
    struct BigLower { data: alloc::vec::Vec<u8> }
    impl fs::Lower for BigLower {
        fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
            if path == b"/f" { Ok((fs::KIND_FILE, self.data.len() as u64)) } else { Err(errno::ENOENT) }
        }
        fn read_at(&mut self, _path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
            if off >= self.data.len() { return Ok(0); }
            let n = core::cmp::min(out.len(), self.data.len() - off);
            out[..n].copy_from_slice(&self.data[off..off + n]);
            Ok(n)
        }
        fn readlink(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(errno::EINVAL) }
        fn readdir(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Ok(0) }
        fn write_at(&mut self, _path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
            if off + data.len() > self.data.len() { return Err(errno::ENOSPC); }
            self.data[off..off + data.len()].copy_from_slice(data);
            Ok(data.len())
        }
    }

    #[test]
    fn fs_wire_page_get_put_file_backed_mmap() {
        use crate::fs::SESS_HDR;
        let mut data = alloc::vec![0u8; 8192];
        data[..5].copy_from_slice(b"hello");
        data[4096..4100].copy_from_slice(b"page");
        let mut b = BigLower { data };
        b.data.truncate(5000);
        let mut sess = fsd::FsSession::new();
        // PAGE_GET at off 0: fills the attached frame data area, zero-padded.
        let mut f = [0u8; SESS_HDR + 4096];
        f[..2].copy_from_slice(b"/f");
        for x in f[SESS_HDR..].iter_mut() { *x = 0xAA; }
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_PAGE_GET, 4096, 0, f.len()), f.as_mut_ptr(), f.len()) };
        assert!(!r.is_err(), "page_get errno {}", r.errno());
        assert_eq!(r.value(), 4096);
        assert_eq!(&f[SESS_HDR..SESS_HDR + 5], b"hello");
        assert_eq!(&f[SESS_HDR + 4096 - 4..SESS_HDR + 4096], b"\0\0\0\0"); // zero-padded
        // PAGE_GET at page 1 (off 4096).
        let mut f2 = [0u8; SESS_HDR + 4096];
        f2[..2].copy_from_slice(b"/f");
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_PAGE_GET, 4096, 4096, f2.len()), f2.as_mut_ptr(), f2.len()) };
        assert_eq!(r.value(), 904); // 5000 - 4096
        assert_eq!(&f2[SESS_HDR..SESS_HDR + 4], b"page");
        // PAGE_PUT: write a modified page back at off 0.
        let mut f3 = [0u8; SESS_HDR + 4096];
        f3[..2].copy_from_slice(b"/f");
        f3[SESS_HDR..SESS_HDR + 6].copy_from_slice(b"HELLO!");
        let r = unsafe { sess.handle(&mut b, &fsreq(fs::OP_PAGE_PUT, 4096, 0, f3.len()), f3.as_mut_ptr(), f3.len()) };
        assert!(!r.is_err(), "page_put errno {}", r.errno());
        assert_eq!(&b.data[..6], b"HELLO!");
    }
}

#[cfg(test)]
mod store_tests;
