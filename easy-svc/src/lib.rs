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
    pub const HEADER_WORDS: usize = 2;
    pub const ENTRY_WORDS: usize = 4; // 32 bytes
}

pub mod loader {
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
