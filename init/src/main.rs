//! init — the shared root task / service manager.
//!
//! Runs as the kernel's root task. Its responsibilities are policy-free
//! mechanism:
//!   * parse the service manifest (`easy-svc::manifest`) from the boot
//!     manifest frame (startup cap slot 0; `0` = no services);
//!   * for each service: create a fresh VSpace + root CNode (large, slots at
//!     64+), retype a 2 MiB static-PIE image frame + stack frame + IPC buffer
//!     frame + TCB + SchedContext, map the image at `IMAGE_BASE`, write the
//!     startup page at `STARTUP_VA`, copy the service's shared capabilities
//!     (endpoints from the manifest descriptor's cap list) into its CNode,
//!     write initial registers and resume it;
//!   * supervise: poll fault endpoints, restart crashed persistent services.
//!
//! This is the single service-spawning implementation: zone/launcher
//! should call into the same manifest + startup conventions rather than
//! duplicating TCB/VSpace setup.
//!
//! Startup cap convention (root task):
//!   slot 0  = manifest frame (read-only, mapped by the kernel)
//!   slot 16 = boot untyped (first untyped cap, per BootInfo)

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{caps, initctl, loader, manifest, startup};
use easy_svc::service::{CAP_OWN_EP, CAP_OWN_REPLY, CAP_IF_KIND, CAP_DEV_BASE, CAP_DEV_BASE_MASK, CAP_DEV_VIRTIO, CAP_DEV_VIRTIO_ID_MASK, CAP_UNTYPED, CAP_DMA_UNTYPED, CAP_IO_SPACE, RESTART_ALWAYS, RESTART_ON_FAULT};
use easy_svc::proto::IF_INIT_CTL;
use easy_svc::initctl::{SPAWN_FROM_MANIFEST, SPAWN_HAS_STARTUP};

/// VA in init's VSpace where the active manifest read from the boot disk is
/// mapped (one 2 MiB scratch frame).
#[cfg(target_arch = "riscv64")]
const DISK_MANIFEST_VA: u64 = 0x31_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const DISK_MANIFEST_VA: u64 = 0x88_0000_0000;
/// Scratch VA where the candidate manifest Frame (OP_APPLY_MANIFEST extra cap)
/// is mapped while init diffs it against the active manifest.
#[cfg(target_arch = "riscv64")]
const CAND_MANIFEST_VA: u64 = 0x31_2000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CAND_MANIFEST_VA: u64 = 0x91_0000_0000;
/// VA of the previous-manifest frame (rollback support).
#[cfg(target_arch = "riscv64")]
const PREV_MANIFEST_VA: u64 = 0x31_4000_0000;
#[cfg(not(target_arch = "riscv64"))]
const PREV_MANIFEST_VA: u64 = 0x91_4000_0000;
/// Scratch VA of the rollback copy (the previous manifest copied here before
/// apply_manifest saves the outgoing active manifest into PREV).
#[cfg(target_arch = "riscv64")]
const ROLLBACK_TMP_VA: u64 = 0x31_6000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ROLLBACK_TMP_VA: u64 = 0x91_6000_0000;

/// Embedded manifest frame VA (the kernel maps root-task frames at fixed VAs
/// only for the bootinfo page; a manifest frame is handed to init as a
/// startup cap and mapped by the very first bytes of this task).
/// Radix (slot-count bits) of every child service's root CNode; its CPtr depth
/// is 12 (no guard) as required by seL4 CNode_* / Untyped_Retype lookups.
// Child root CNode radix: 16 -> 65536 slots (2 MiB of untyped per service),
// so a service can hold many Frames/heap pages (issue #36: 4096 slots capped
// easy-alloc heap growth at ~16 MiB). seL4 CPtrs are 64-bit and the guarded
// root cap resolves them directly for any radix.
const CHILD_CNODE_DEPTH: u64 = 16;

/// Per-service object-arena untyped size bounds. Every object of a service
/// (VSpace, CNode, image/stack/arena Frames, TCB, SC, PageTables, declared
/// child untypeds) is carved from the service's own arena untyped so that
/// `CNode_Revoke` on the arena reclaims the whole service atomically when it
/// faults and is restarted.
const MIN_ARENA_BITS: u32 = 24; // 16 MiB
const MAX_ARENA_BITS: u32 = 27; // 128 MiB
#[allow(dead_code)]
const HDR_FRAME_BYTES: u64 = 2 << 20;

/// Fixed VAs in init's VSpace used while copying a clean service image frame
/// into the per-spawn working frame (both 2 MiB aligned, below USER_TOP).
#[cfg(target_arch = "riscv64")]
const CLEAN_VA: u64 = 0x33_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CLEAN_VA: u64 = 0x8A_0000_0000;
#[cfg(target_arch = "riscv64")]
const WORK_TMP_VA: u64 = 0x34_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const WORK_TMP_VA: u64 = 0x8B_0000_0000;

static mut MANIFEST_VA: u64 = 0;
/// Manifest parameters of the active generation (for supervised restarts).
static mut MANIFEST_N: usize = 0;
/// First transient (per-service, arena-reclaimable) slot in init's CNode.
static mut INIT_SLOT_BASE: u64 = 0;

/// Provided-interface endpoints (permanent for the boot lifetime), including
/// the `IF_INIT_CTL` control endpoint.
static mut IFACES: [IfaceEp; 32] = [IfaceEp { kind: 0, ep_slot: 0 }; 32];
static mut NIFACES: usize = 0;

/// Shared request endpoint receiving every service fault (`TCB_SetSchedParams`
/// fault endpoint, badged per service with `service_index + 1`).
/// Runtime manifest activation state (OP_APPLY_MANIFEST / OP_ROLLBACK_MANIFEST):
/// the active manifest bytes live in a 2 MiB Frame mapped at DISK_MANIFEST_VA
/// (the same VA used for the boot manifest). A second 2 MiB Frame holds the
/// previous manifest for rollback. `ACTIVE_MANIFEST_LEN` is the byte length.
static mut ACTIVE_MANIFEST_LEN: usize = 0;
static mut PREV_MANIFEST_LEN: usize = 0;
static mut ACTIVE_MANIFEST_GEN: u64 = 0;
/// Current boot slot/generation for OP_MANIFEST_BOOT (active slot at boot).
static mut BOOT_SLOT: u8 = 1;
static mut BOOT_GEN: u64 = 0;
/// True when the runtime-manifest frames were allocated (after boot).
#[allow(dead_code)]
static mut MANIFEST_FRAME_READY: bool = false;
/// Block device handle for image re-loading during OP_APPLY_MANIFEST. Kept
/// alive for the whole init lifetime (the disk is only used by init before
/// stored starts; afterwards runtime manifest activation reuses the loaded
/// clean image frames instead).
#[allow(dead_code)]
static mut BLK_READY: bool = false;

static mut FAULT_EP: u64 = 0;
/// `init` control endpoint (`IF_INIT_CTL`).
static mut CTL_EP: u64 = 0;
/// Reply objects owned by init for its fault/control receive loops.
static mut FAULT_REPLY: u64 = 0;
static mut CTL_REPLY: u64 = 0;

const MAX_SVC: usize = 64;
/// Persistent service image frames (2 MiB each) kept across restarts so a
/// respawned service is loaded without touching the disk (which `store` owns
/// after boot).
const MAX_SVC_IMG: usize = 64;

#[derive(Clone, Copy)]
struct SvcState {
    present: bool,
    /// Permanent request endpoint cap in init's CNode (own_ep).
    ep: u64,
    /// Permanent Reply object cap in init's CNode (own_reply).
    reply: u64,
    /// Badged fault-endpoint cap in init's CNode installed in the service TCB.
    fault_cap: u64,
    /// Persistent object-arena child untyped cap slot in init's CNode.
    arena: u64,
    arena_bits: u32,
    /// Declared RAM untyped slots (init CNode) carved outside the arena.
    ut_n: u8,
    ut_slots: [u64; 8],
    tcb: u64,
    #[allow(dead_code)]
    restarts: u32,
    /// Guarded CNode capability of the child (init's CNode slot), kept so
    /// initctl can grant/revoke capabilities in the child's CSpace at runtime
    /// (OP_GRANT_CAP / OP_REVOKE_CAP). Cleared on reclaim.
    cnode: u64,
    /// Persistent image frame caps in init's CNode (loaded once at first spawn).
    img_n: u16,
    img_frames: u16,
    img_slots: [u64; MAX_SVC_IMG],
    /// Per-spawn derived mapping cap slots (init CNode) mapped into the
    /// current child VSpace; deleted before the next respawn.
    #[allow(dead_code)]
    map_n: u16,
    #[allow(dead_code)]
    map_slots: [u64; MAX_SVC_IMG],
}
const EMPTY_SVC: SvcState = SvcState {
    present: false, ep: 0, reply: 0, fault_cap: 0, arena: 0, arena_bits: 0,
    ut_n: 0, ut_slots: [0; 8], tcb: 0, cnode: 0,
    restarts: 0, img_n: 0, img_frames: 0, img_slots: [0; MAX_SVC_IMG],
    map_n: 0, map_slots: [0; MAX_SVC_IMG],
};
static mut SVC_ST: [SvcState; MAX_SVC] = [EMPTY_SVC; MAX_SVC];

/// Dependency graph (P0-dyn): per service, the indices of the manifest
/// services it depends on (`deps` names resolved at boot). Used for cascade
/// restarts (a service that faults restarts its dependents) and OP_DEPS.
/// Runtime configuration overlay (OP_APPLY_OVERRIDE): per-service argv/env
/// replacement and scheduler/policy overrides applied at the next spawn.
/// Zero lengths / zero numbers mean "use the manifest value".
static mut OVR_ENV: [[u8; 256]; MAX_SVC] = [[0; 256]; MAX_SVC];
static mut OVR_ENV_LEN: [u16; MAX_SVC] = [0; MAX_SVC];
static mut OVR_ARGV: [[u8; 256]; MAX_SVC] = [[0; 256]; MAX_SVC];
static mut OVR_ARGV_LEN: [u16; MAX_SVC] = [0; MAX_SVC];
static mut OVR_PRIO: [u8; MAX_SVC] = [0; MAX_SVC];
static mut OVR_BUDGET: [u64; MAX_SVC] = [0; MAX_SVC];
static mut OVR_PERIOD: [u64; MAX_SVC] = [0; MAX_SVC];
static mut OVR_HAS: [bool; MAX_SVC] = [false; MAX_SVC];
static mut DEP_N: [u8; MAX_SVC] = [0; MAX_SVC];
static mut DEP_IDX: [[u8; initctl::MAX_DEPS]; MAX_SVC] = [[0; initctl::MAX_DEPS]; MAX_SVC];

/// Resolve the manifest `deps` of service `i` into DEP_IDX[i] (names are
/// NUL-separated in the manifest record). Called once after the manifest is
/// parsed.
unsafe fn resolve_deps(i: usize) {
    if i >= MANIFEST_N.min(MAX_SVC) { return; }
    let va = MANIFEST_VA as usize;
    let base = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
    let deps_off = rd32(va, base + 56) as usize;
    let deps_len = rd32(va, base + 60) as usize;
    if deps_len == 0 { DEP_N[i] = 0; return; }
    let p = va as *const u8;
    let mut k = 0usize;
    let mut n = 0usize;
    while k < deps_len && n < initctl::MAX_DEPS {
        let st = k;
        while k < deps_len && core::ptr::read_volatile(p.add(deps_off + k)) != 0 { k += 1; }
        let name = core::slice::from_raw_parts(p.add(deps_off + st), k - st);
        if !name.is_empty() {
            let mut j = 0usize;
            while j < MANIFEST_N.min(MAX_SVC) {
                let (svc, _) = service(va, j);
                if svc.name == name { DEP_IDX[i][n] = j as u8; n += 1; break; }
                j += 1;
            }
        }
        k += 1;
    }
    DEP_N[i] = n as u8;
}

/// True when service `dep` depends (directly) on service `of`.
unsafe fn depends_on(dep: usize, of: usize) -> bool {
    if dep >= MAX_SVC { return false; }
    for k in 0..DEP_N[dep] as usize {
        if DEP_IDX[dep][k] as usize == of { return true; }
    }
    false
}

/// Per-service dynamic policy override (`OP_SET_POLICY`): policy 0xff =
/// use the manifest value; max_restarts = restart budget before the service
/// is marked unhealthy (stopped) by the supervisor.
#[derive(Clone, Copy)]
struct SvcPolicy { policy: u8, max_restarts: u32, stopped: bool }
const EMPTY_POLICY: SvcPolicy = SvcPolicy { policy: 0xff, max_restarts: initctl::DEFAULT_MAX_RESTARTS, stopped: false };
static mut SVC_POLICY: [SvcPolicy; MAX_SVC] = [EMPTY_POLICY; MAX_SVC];

/// Dynamic spawn slots (OP_SPAWN): 8 on-demand instances at indices
/// `MANIFEST_N .. MANIFEST_N+8`. Each has its own request endpoint, Reply
/// object and badged fault/exit cap; the image/args frame is copied into the
/// normal clean image frames and spawned through the same `spawn_svc` path as
/// manifest services (the manifest entry is synthesised in `DYN_SVC`).
const MAX_DYN: usize = 8;
#[derive(Clone, Copy)]
struct DynSvc {
    used: bool,
    name_hash: u32,
    image_hash: u64,
    image_len: u64,
    entry: u64,
    priority: u8,
    budget: u64,
    period: u64,
    /// Manifest-style cap words (bit layout of `easy_svc::service`).
    caps: [u64; 12],
    ncaps: u8,
    /// Startup argv/env strings (NUL-joined) copied from the startup frame.
    argv: [u8; 256],
    argv_len: u16,
    env: [u8; 256],
    env_len: u16,
    exited: bool,
    #[allow(dead_code)]
    restarts: u32,
}
const EMPTY_DYN: DynSvc = DynSvc {
    used: false, name_hash: 0, image_hash: 0, image_len: 0, entry: 0,
    priority: 0, budget: 0, period: 0, caps: [0; 12], ncaps: 0,
    argv: [0; 256], argv_len: 0, env: [0; 256], env_len: 0,
    exited: false, restarts: 0,
};
static mut DYN: [DynSvc; MAX_DYN] = [EMPTY_DYN; MAX_DYN];
static mut DYN_N: usize = 0;
/// Badge base for dynamic children's IF_INIT_CTL cap (>= 0x40, distinct from
/// manifest fault badges 1..=MAX_SVC).
const DYN_BADGE_BASE: u64 = 0x40;

/// A dynamic service's manifest record (name, argv/env and caps are stored in
/// DYN[]; entry/priority/budget are set on SVC_ST).
static mut DYN_NAME: [u8; 32] = [0; 32];
static mut DYN_CAPS: [u64; 12] = [0; 12];
static mut DYN_ARGV: [u8; 256] = [0; 256];
static mut DYN_ENV: [u8; 256] = [0; 256];
static mut DYN_ARGV_LEN: usize = 0;
static mut DYN_ENV_LEN: usize = 0;
static mut DYN_NAME_LEN: usize = 0;
static mut DYN_PROVIDES: u32 = 0;
static mut DYN_ENTRY: u64 = 0;
static mut DYN_PRIO: u8 = 0;
static mut DYN_BUDGET: u64 = 0;
static mut DYN_PERIOD: u64 = 0;
static mut DYN_HASH: u64 = 0;
static mut DYN_ILEN: u64 = 0;
static mut DYN_RFS_HASH: u64 = 0;
static mut DYN_RFS_LEN: u64 = 0;

/// Build a `Svc` view for a dynamic slot `idx` from the `DYN[]` entry.
unsafe fn dyn_svc(idx: usize) -> Svc<'static> {
    let d = DYN[idx];
    DYN_NAME_LEN = 0;
    // Name is "dyn" + hash decimal (short unique ASCII name).
    let mut n = 0usize;
    for &b in b"dyn-" { DYN_NAME[n] = b; n += 1; }
    let mut v = d.name_hash as u64;
    let mut digits = [0u8; 10];
    let mut nd = 0usize;
    if v == 0 { digits[0] = b'0'; nd = 1; }
    while v > 0 { digits[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
    while nd > 0 { nd -= 1; DYN_NAME[n] = digits[nd]; n += 1; }
    DYN_NAME_LEN = n;
    DYN_ARGV[..d.argv_len as usize].copy_from_slice(&d.argv[..d.argv_len as usize]);
    DYN_ARGV_LEN = d.argv_len as usize;
    DYN_ENV[..d.env_len as usize].copy_from_slice(&d.env[..d.env_len as usize]);
    DYN_ENV_LEN = d.env_len as usize;
    DYN_CAPS[..d.ncaps as usize].copy_from_slice(&d.caps[..d.ncaps as usize]);
    DYN_ENTRY = d.entry;
    DYN_PRIO = d.priority;
    DYN_BUDGET = d.budget;
    DYN_PERIOD = d.period;
    DYN_HASH = d.image_hash;
    DYN_ILEN = d.image_len;
    DYN_PROVIDES = 0;
    DYN_RFS_HASH = 0;
    DYN_RFS_LEN = 0;
    Svc {
        name: &DYN_NAME[..DYN_NAME_LEN],
        entry: DYN_ENTRY,
        image_len: DYN_ILEN as usize,
        argv: &DYN_ARGV[..DYN_ARGV_LEN],
        argv_len: DYN_ARGV_LEN,
        env: &DYN_ENV[..DYN_ENV_LEN],
        env_len: DYN_ENV_LEN,
        caps: &DYN_CAPS[..(d.ncaps as usize).min(12)],
        sc_budget: DYN_BUDGET,
        sc_period: DYN_PERIOD,
        priority: DYN_PRIO,
        image_hash: DYN_HASH,
        image_len64: DYN_ILEN,
        rootfs_hash: DYN_RFS_HASH,
        rootfs_len: DYN_RFS_LEN,
        restart: 0,
    }
}
impl DynSvc {
    #[allow(dead_code)]
    fn caps_n_slice(&self) -> usize { (self.ncaps as usize).min(self.caps.len()) }
}
/// VAs in init's VSpace used to temporarily map each child image frame (one
/// 2 MiB page per slot) while init reads the ELF segment bytes straight from
/// the disk content store into it. No whole-image staging buffer exists.
#[cfg(target_arch = "riscv64")]
const IMG_LOAD_VA: u64 = 0x32_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const IMG_LOAD_VA: u64 = 0x89_0000_0000;

/// Slot of the seL4 device untyped from BootInfo whose physical range covers
/// `paddr` (BootInfo descriptor: paddr, sizeBits, isDevice). Selecting by
/// physical base is the seL4 mechanism (`create_untypeds_for_region`); the
/// slot order of device untypeds is not part of the ABI.
fn device_untyped_slot_at(paddr: u64) -> Option<u64> {
    unsafe {
        let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
        let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
        for i in 0..cnt {
            let (base, bits, dev) = e::bootinfo_untyped_desc(i as usize);
            if !dev || bits >= 64 { continue; }
            let size = 1u64.checked_shl(bits as u32).unwrap_or(0);
            if paddr >= base && paddr < base.saturating_add(size) {
                return Some(start + i);
            }
        }
        None
    }
}

/// ACPI discovery for `platform` (issue #19): the RSDP lives in the legacy
/// BIOS area (0xf0000..0x100000, 16-byte aligned; seL4 `acpi_get_rsdp`). init
/// scans the BIOS device untyped, validates the ACPI 1.0 checksum, and reads
/// the XSDT/RSDT physical address from the RSDP. It returns
/// `(rsdp_pa, table_root_pa)` where `table_root_pa` is the XSDT (ACPI 2.0+)
/// or RSDT (ACPI 1.0) physical address; `(0, 0)` when no ACPI is present.
#[cfg(target_arch = "x86_64")]
unsafe fn acpi_discover() -> (u64, u64) {
    const BIOS_SCAN_VA: u64 = 0x88_4000_0000;
    let ut = match device_untyped_slot_at(0xf0000) { Some(s) => s, None => return (0, 0) };
    let mut found = (0u64, 0u64);
    // Keep every retyped Frame cap alive until the scan finishes: seL4
    // Untyped_Retype resets a childless untyped (freeIndex = 0), so deleting
    // each Frame before retyping the next would return page 0 again.
    let mut frames = [0u64; 16];
    let mut nf = 0usize;
    for pg in 0..16u64 {
        let frame = match caps::create_frame_from(ut) { Ok(f) => f, Err(_) => break };
        frames[nf] = frame;
        nf += 1;
        let pa = e::frame_get_address(frame).unwrap_or(0);
        if pa == 0 { break; }
        let va = BIOS_SCAN_VA + pg * 0x1000;
        if caps::frame_map(frame, e::SELF_VSPACE, va, e::CAP_READ, 0).is_err() { continue; }
        let p = va as *const u8;
        let mut off = 0usize;
        while off + 20 <= 0x1000 {
            let sig = core::slice::from_raw_parts(p.add(off), 8);
            if sig == b"RSD PTR " {
                let mut sum: u8 = 0;
                for i in 0..20 { sum = sum.wrapping_add(*p.add(off + i)); }
                if sum == 0 {
                    let rev = *p.add(off + 15);
                    let rd32 = |o: usize| -> u32 {
                        u32::from_le_bytes([*p.add(off + o), *p.add(off + o + 1),
                                            *p.add(off + o + 2), *p.add(off + o + 3)])
                    };
                    let rd64 = |o: usize| -> u64 {
                        let lo = rd32(o) as u64;
                        let hi = rd32(o + 4) as u64;
                        lo | (hi << 32)
                    };
                    let table_root = if rev >= 2 { rd64(24) } else { rd32(16) as u64 };
                    found = (pa + off as u64, table_root);
                    break;
                }
            }
            off += 16;
        }
        let _ = e::frame_unmap(frame);
        if found.0 != 0 { break; }
    }
    for i in 0..nf { let _ = e::cnode_delete(frames[i], e::ROOT_DEPTH as u64); }
    found
}

/// Write `LABEL=<16 hex digits>\0` into `buf`; returns the length written.
#[cfg(target_arch = "x86_64")]
fn put_hex_env(buf: &mut [u8; 96], label: &[u8], v: u64) -> usize {
    let mut pos = 0usize;
    for &b in label { if pos < buf.len() { buf[pos] = b; pos += 1; } }
    let mut h = [0u8; 16];
    for i in 0..16 { let n = ((v >> (60 - i * 4)) & 0xf) as u8; h[i] = if n < 10 { b'0' + n } else { b'a' + n - 10 }; }
    for &b in &h { if pos < buf.len() { buf[pos] = b; pos += 1; } }
    if pos < buf.len() { buf[pos] = 0; pos += 1; }
    pos
}
/// Append a decimal number (no leading zeros except `0`) into the startup env
/// buffer via `put`.
fn put_dec8<F: FnMut(u8, &mut usize)>(put: &mut F, len: &mut usize, v: u64) {
    let mut d = [0u8; 4]; let mut dn = 0usize; let mut v = v;
    if v == 0 { d[0] = b'0'; dn = 1; }
    while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
    while dn > 0 { dn -= 1; put(d[dn], len); }
}
/// Append a decimal number (up to 12 digits) into the startup env buffer.
fn put_dec32<F: FnMut(u8, &mut usize)>(put: &mut F, len: &mut usize, v: u64) {
    let mut d = [0u8; 12]; let mut dn = 0usize; let mut v = v;
    if v == 0 { d[0] = b'0'; dn = 1; }
    while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
    while dn > 0 { dn -= 1; put(d[dn], len); }
}
/// A scanned virtio-mmio device: the virtio DeviceID and the 4 KiB Frame cap
/// retyped from the seL4 device untyped that covers its MMIO window. init
/// keeps these Frames in its own CNode and copies one to each driver that
/// declares `VirtioDevice { device_id, .. }`.
#[derive(Clone, Copy)]
struct VirtioDev { did: u8, frame: u64, window_off: u64 }
static mut VIRTIO_DEVS: [VirtioDev; 32] = [VirtioDev { did: 0, frame: 0, window_off: 0 }; 32];
static mut VIRTIO_N: usize = 0;
/// PCI ECAM config-space Frame (first 4 KiB page at the machine's ECAM base,
/// e.g. 0xe000_0000 on microvm or 0xb000_0000 on q35), retyped from the ECAM
/// device untyped BEFORE the virtio-mmio scan consumes free_index.
static mut ECAM_FRAME: u64 = 0;
/// Physical base of the machine's PCI ECAM (0 = none).
static mut ECAM_BASE_PA: u64 = 0;
/// PCI transport devices found by scanning ECAM (virtio-pci on q35).
#[derive(Clone, Copy)]
struct PciVirtioDev {
    did: u8,
    bus: u8,
    dev: u8,
    func: u8,
    /// 4 KiB Frame cap of this function's ECAM config page.
    ecam: u64,
    /// Per-BAR 4 KiB page Frame caps (up to 8 pages per BAR, BARs 0..5).
    bars: [[u64; 8]; 6],
    bar_pages: [u8; 6],
}
static mut PCI_DEVS: [PciVirtioDev; 16] = [PciVirtioDev { did: 0, bus: 0, dev: 0, func: 0, ecam: 0, bars: [[0; 8]; 6], bar_pages: [0; 6] }; 16];
static mut PCI_N: usize = 0;
/// ACPI RSDP physical address + XSDT/RSDT physical address (issue #19),
/// discovered by `acpi_discover()` at platform spawn and passed to `platform`
/// via the `ACPI_RSDP_PA` / `ACPI_ROOT_PA` startup env.
#[allow(dead_code)]
static mut ACPI_RSDP_PA: u64 = 0;
#[allow(dead_code)]
static mut ACPI_ROOT_PA: u64 = 0;
/// Physical base of the ACPI table region granted to `platform` (0 = none).
#[allow(dead_code)]
static mut ACPI_TABLE_BASE: u64 = 0;
/// Number of 4 KiB ACPI table pages granted to `platform` (0 = none).
#[allow(dead_code)]
static mut ACPI_TABLE_PAGES: u64 = 0;
/// True when the GED register page Frame was granted to `platform`.
#[allow(dead_code)]
static mut ACPI_GED_FRAME_GRANTED: bool = false;
/// PCI requester id (bus<<8|dev<<3|fn) of the virtio-pci function granted to
/// the service currently being spawned (0 = none); passed to the driver as
/// env `VIRTIO_PCI_RID=<dec>` so it can create its DMA domain.
static mut VIRTIO_PCI_RID: u64 = 0;

/// Scan the seL4 device untypeds for virtio-mmio windows: retype one 4 KiB
/// Frame per device untyped page, Page_Map it temporarily with device
/// attributes in init's VSpace, and read the virtio magic/version/deviceid
/// registers at every 0x200-aligned window offset in the page. This selects
/// devices by the virtio DeviceID (a hardware fact), not by BootInfo slot
/// order (which is not part of the seL4 ABI).
#[cfg(target_arch = "riscv64")]
const VIRTIO_SCAN_VA: u64 = 0x35_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const VIRTIO_SCAN_VA: u64 = 0x7600_1000_0000;

/// Collect all virtio-mmio windows inside one huge seL4 device untyped (e.g.
/// the x86 512 MiB PCI/MMIO hole 0xe0000000..0x100000000). Untyped_Retype
/// allocates sequentially from `free_index`, so init walks through the region
/// with 2 MiB frames up to the 2 MiB chunk containing `want_base`, then
/// retypes 4 KiB frames around the declared scan base and reads the virtio
/// magic/version/DeviceID registers.
#[allow(dead_code)]
unsafe fn scan_virtio_untyped(slot: u64, base: u64, size: u64, want_base: u64) {
    let scan_end = want_base.saturating_add(0x200 * 32).min(base.saturating_add(size));
    let chunk = 2u64 << 20;
    // Walk 2 MiB frames from the current allocation boundary to the chunk
    // containing `want_base`; a placeholder keeps free_index from resetting.
    let placeholder = match caps::create_frame_from(slot) { Ok(v) => v, Err(_) => return };
    let mut cur = (base + 0x1000 + chunk - 1) & !(chunk - 1);
    let target_chunk = want_base & !(chunk - 1);
    while cur < target_chunk {
        let big = caps::alloc_slot();
        let ty = {
            #[cfg(target_arch = "x86_64")] { e::OT_X86_LARGE_PAGE }
            #[cfg(target_arch = "aarch64")] { e::OT_ARM_LARGE_PAGE }
            #[cfg(target_arch = "riscv64")] { e::OT_RISCV_MEGA_PAGE }
        };
        if e::untyped_retype(slot, ty, 21, e::SELF_CNODE, 0, 0, big, 1).is_err() { break; }
        let p = e::frame_get_address(big).unwrap_or(0);
        let _ = e::cnode_delete(big, e::ROOT_DEPTH as u64);
        if p == 0 { break; }
        cur = p + chunk;
    }
    // Retype 4 KiB frames from the current boundary through scan_end and
    // inspect every 0x200-spaced virtio-mmio window in each page.
    let mut page = cur.max(want_base);
    while page < scan_end {
        let frame = match caps::create_frame_from(slot) { Ok(f) => f, Err(_) => break };
        let p = e::frame_get_address(frame).unwrap_or(0);
        if p == 0 { let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64); break; }
        if p < want_base || p >= scan_end {
            let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
            if p >= scan_end { break; }
            page = p + 0x1000;
            continue;
        }
        // Each scanned page gets its own VA slot: seL4 Frame caps never move
        // once mapped, and scanning many 4 KiB pages at one VA would fail with
        // DeleteFirst when a new frame is mapped over an old, still-live one.
        let page_va = VIRTIO_SCAN_VA + ((p - want_base) & 0x3fff) * 0x1000;
        if caps::frame_map(frame, e::SELF_VSPACE, page_va, e::CAP_READ_WRITE, 0).is_ok() {
            let w = page_va as *const u32;
            let mut off = 0u64;
            let mut any = false;
            while off < 0x1000 {
                let q = w.add((off / 4) as usize);
                let magic = core::ptr::read_volatile(q);
                let version = core::ptr::read_volatile(q.add(1));
                let did = core::ptr::read_volatile(q.add(2));
                if magic == 0x7472_6976 && version >= 2 && did != 0 {
                    let copy = caps::alloc_slot();
                    if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, frame,
                                     e::ROOT_DEPTH as u64, e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
                        && VIRTIO_N < 32
                    {
                        VIRTIO_DEVS[VIRTIO_N] = VirtioDev { did: did as u8, frame: copy, window_off: off };
                        VIRTIO_N += 1;
                        any = true;

                    } else if VIRTIO_N >= 32 {
                        let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
                    } else {
                        let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
                    }
                }
                off += 0x200;
                let _ = off;
            }
            let _ = e::frame_unmap(frame);
            if any { let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64); let _ = placeholder; return; }
        }
        let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
        page = p + 0x1000;
    }
    let _ = placeholder;
}

unsafe fn scan_virtio_devices() {
    let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
    let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
    for i in 0..cnt {
        if VIRTIO_N >= 32 { break; }
        let (base, bits, dev) = e::bootinfo_untyped_desc(i as usize);
        if !dev || bits < 12 || bits > 30 { continue; }
        let _ = base;
        let slot = start + i;
        let size = 1u64 << bits;
        if size <= 0x10000 {
            // Small device untyped: page-granular window scan (DT platforms).
            // Every 4 KiB device untyped is its own device window; retype one
            // Frame per untyped and map it at a distinct scan VA. (The old
            // loop retyped the same untyped `pages` times, which failed for
            // size == 4 KiB and re-mapped identical pages at one VA.)
            let _pages = size / 0x1000;
            let frame = match caps::create_frame_from(slot) { Ok(f) => f, Err(_) => continue };
            let paddr = e::frame_get_address(frame).unwrap_or(0);
            // One scan slot per device untyped index so the VA is unique and
            // never collides with an already-mapped scan page.
            let page_va = VIRTIO_SCAN_VA + ((slot & 0x3f) * 0x1000);
            if caps::frame_map(frame, e::SELF_VSPACE, page_va, e::CAP_READ_WRITE, 0).is_err() {
                let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
                continue;
            }
            let p = page_va as *const u32;
            // On aarch64 the virtio-mmio windows are 0x200-strided inside a
            // single 4 KiB device page; on riscv64 each window is its own
            // 4 KiB page (0x1000 stride) and the rest of the page is unmapped
            // in QEMU (reading past offset 0 would raise a load access fault).
            #[cfg(target_arch = "riscv64")]
            let offs: [u64; 1] = [0];
            #[cfg(not(target_arch = "riscv64"))]
            let offs: [u64; 8] = [0, 0x200, 0x400, 0x600, 0x800, 0xa00, 0xc00, 0xe00];
            let mut oi = 0usize;
            while oi < offs.len() {
                let off = offs[oi]; oi += 1;
                let w = p.add((off / 4) as usize);
                let magic = core::ptr::read_volatile(w);
                if magic != 0x7472_6976 { continue; }
                let version = core::ptr::read_volatile(w.add(1));
                let did = core::ptr::read_volatile(w.add(2));
                if magic == 0x7472_6976 && version >= 2 && did != 0 {
                    let copy = caps::alloc_slot();
                    if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, frame,
                                     e::ROOT_DEPTH as u64, e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
                        && VIRTIO_N < 32
                    {
                        VIRTIO_DEVS[VIRTIO_N] = VirtioDev { did: did as u8, frame: copy, window_off: off };
                        VIRTIO_N += 1;
                    } else if VIRTIO_N >= 32 {
                        let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
                    }
                }
                let _ = off;
            }
            let _ = e::frame_unmap(frame);
            let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
            let _ = paddr;
        }
    }
    // Huge device untyped(s): one pass over the x86 microvm MMIO window
    // (0xfeb0_0000) collecting every virtio-mmio DeviceID. Other platforms
    // expose 4 KiB device untypeds, handled above.
    #[cfg(target_arch = "x86_64")]
    {
        const VIRTIO_BASE: u64 = 0xfeb0_0000;
        let (ustart, uend) = e::bootinfo_region(e::BI_UNTYPED);
        let ucnt = uend.saturating_sub(ustart).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
        for i in 0..ucnt {
            if VIRTIO_N >= 32 { break; }
            let (base, bits, dev) = e::bootinfo_untyped_desc(i as usize);
            if !dev || bits < 12 || bits > 30 { continue; }
            if base <= VIRTIO_BASE && VIRTIO_BASE < base + (1u64 << bits) {
                scan_virtio_untyped(ustart + i, base, 1u64 << bits, VIRTIO_BASE);
            }
        }
    }
}


/// virtio DeviceID for a service by its manifest name (virtio-* drivers).
fn svc_virtio_did(name: &[u8]) -> u8 {
    if name == b"virtio-netd" { 1 }
    else if name == b"virtio-blkd" || name == b"stored" { 2 }
    else if name == b"virtio-seriald" || name == b"virtio-console" { 3 }
    else if name == b"virtio-rngd" { 4 }
    else if name == b"virtio-balloond" { 5 }
    else if name == b"virtio-gpud" { 16 }
    else if name == b"virtio-inputd" { 18 }
    else if name == b"audiod" { 25 }
    else { 0 }
}

/// Frame cap for the virtio-mmio device with this virtio DeviceID.
unsafe fn virtio_device_frame(did: u8) -> Option<u64> {
    for i in 0..VIRTIO_N {
        if VIRTIO_DEVS[i].did == did { return Some(VIRTIO_DEVS[i].frame); }
    }
    None
}

// ---- virtio-pci discovery (q35 / i440fx; no virtio-mmio there) -----------

/// Fixed VA where init maps a 4 KiB ECAM function page while scanning
/// (P4.16: shared by all architectures; on riscv64 the VA space is 39-bit).
#[cfg(target_arch = "riscv64")]
const ECAM_SCAN_VA: u64 = 0x3E_4000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ECAM_SCAN_VA: u64 = 0x7600_4000_0000;

/// Find the machine's PCI ECAM base: probe the two standard x86 locations
/// (q35 MMCONFIG 0xb000_0000 and microvm ECAM 0xe000_0000). Returns the base
/// address or 0. Device memory can only be mapped as 4 KiB Frames (device
/// untyped frames are SmallPage-only in easyos), so the ECAM is scanned one
/// function page at a time.
static mut DEV_FRAMES: [(u64, u64); 2048] = [(0, 0); 2048];
static mut DEV_FN: usize = 0;
unsafe fn pci_find_ecam() -> u64 {
    // P4.16 generic ECAM discovery: probe the standard PCIe ECAM windows that
    // QEMU firmware exposes on each machine type (they are laid out
    // differently per machine and are NOT part of any ABI, so they are
    // candidates probed through the boot memory map's device untypeds, not an
    // assumption):
    //   q35                        0xb000_0000
    //   microvm                    0xe000_0000
    //   arm64 virt (QEMU virt)     0x3f00_0000 (high ECAM at 0x4000_0000_0000)
    //   riscv64 virt (QEMU virt)   0x3000_0000
    let bases: [u64; 4] = [0xb000_0000, 0xe000_0000, 0x3f00_0000, 0x3000_0000];
    for &base in &bases {
        let ut = match device_untyped_slot_at(base) { Some(s) => s, None => continue };
        let f = match caps::create_frame_from(ut) { Ok(f) => f, Err(_) => continue };
        let fpa = e::frame_get_address(f).unwrap_or(0);
        if fpa != base {
            // The untyped's first page is not the ECAM base (e.g. 0xb000_0000
            // on microvm is not an ECAM window): skip it.
            let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64);
            continue;
        }
        if caps::frame_map(f, e::SELF_VSPACE, ECAM_SCAN_VA, e::CAP_READ_WRITE, 0).is_err() {
            let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64);
            continue;
        }
        let id = core::ptr::read_volatile(ECAM_SCAN_VA as *const u32);
        let _ = e::frame_unmap(f);
        // Keep this frame in the cache table so dev_frame() can reuse it.
        if DEV_FN < 2048 { DEV_FRAMES[DEV_FN] = (fpa, f); DEV_FN += 1; }
        else { let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64); }
        let vendor = id & 0xffff;
        if vendor != 0xffff && vendor != 0 { return base; }
    }
    0
}

#[inline]
unsafe fn ecam_r32(va: u64, off: u32) -> u32 {
    core::ptr::read_volatile((va + off as u64) as *const u32)
}
#[inline]
unsafe fn ecam_w32(va: u64, off: u32, v: u32) {
    core::ptr::write_volatile((va + off as u64) as *mut u32, v);
}

/// Retype a 4 KiB Frame for each page of the PCI-hole device untypeds, in
/// ascending physical address order, until `pa` is found. Cached in a table
/// so later requests (BAR pages of different devices) reuse already-retyped
/// frames. Returns the Frame cap or 0.
unsafe fn dev_frame(pa: u64) -> u64 {
    let pa = pa & !0xfff;
    for i in 0..DEV_FN { if DEV_FRAMES[i].0 == pa { return DEV_FRAMES[i].1; } }
    let ut = match device_untyped_slot_at(pa) { Some(s) => s, None => return 0 };
    // Find the untyped's base: pages are handed out sequentially, so walk
    // until we reach `pa` (or overshoot).
    loop {
        let f = match caps::create_frame_from(ut) { Ok(f) => f, Err(_) => return 0 };
        let fpa = e::frame_get_address(f).unwrap_or(0);
        if fpa == 0 { let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64); return 0; }
        if DEV_FN < 2048 {
            DEV_FRAMES[DEV_FN] = (fpa, f); DEV_FN += 1;
        }
        if fpa == pa { return f; }
        if fpa > pa { return 0; }
    }
}

/// Scan the ECAM (one 4 KiB function page per (dev, func), offset in the
/// ECAM untyped = (dev<<15 | func<<12)) for virtio-pci functions, record each
/// device's ECAM function page Frame and BAR page Frames.
unsafe fn scan_pci_virtio(ecam_base: u64) {
    PCI_N = 0;
    if ecam_base == 0 { return; }
    // Boot scan covers the ECAM pages backed by the device untyped starting at
    // `ecam_base` (1 MiB per bus: bus = off>>20, dev = (off>>15)&0x1f). The
    // platform service parses ACPI MCFG from its mapped ACPI tables and can
    // enumerate further buses via OP_PCI_ENUM/OP_PCI_READ (P2.8).
    let ut = match device_untyped_slot_at(ecam_base) { Some(s) => s, None => return };
    let scratch = [0u64; 1];
    let _ = scratch;
    let mut bar_want: [(u64, u16, u8, u8); 512] = [(0, 0, 0, 0); 512]; // (pa, devidx, bar, page)
    let mut nw = 0usize;
    // 32 devices x 8 functions = 256 function pages (bus 0).
    let mut devs: [PciVirtioDev; 16] = [PciVirtioDev { did: 0, bus: 0, dev: 0, func: 0, ecam: 0, bars: [[0; 8]; 6], bar_pages: [0; 6] }; 16];
    let mut dev_bar_idx: [[(u64, u8); 32]; 16] = [[(0, 0); 32]; 16]; // bar pa + page per (device, flat bar page idx)
    let mut nbarpage = [0u8; 16];
    // The untyped's pages are handed out in ascending physical order; derive
    // the device/function from each frame's physical offset from the ECAM
    // base (NOT from the loop index: pci_find_ecam already consumed page 0).
    for _ in 0..256usize {
        let f = match caps::create_frame_from(ut) { Ok(f) => f, Err(_) => break };
        let fpa = e::frame_get_address(f).unwrap_or(0);
        if fpa == 0 { let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64); break; }
        if fpa < ecam_base || fpa >= ecam_base + 0x10_0000 { let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64); break; }
        let off = fpa - ecam_base;
        // PCIe ECAM layout: 1 MiB per bus, 32 KiB per device (32 KiB = 32 dev
        // x 8 func x 4 KiB): bus = off >> 20, dev = (off >> 15) & 0x1f,
        // func = (off >> 12) & 7 (works for bus 0 and bus > 0 — P2.8).
        let bus = (off >> 20) as u8;
        let dev = ((off >> 15) & 0x1f) as u8;
        let func = ((off >> 12) & 7) as u8;

        if DEV_FN < 2048 { DEV_FRAMES[DEV_FN] = (fpa, f); DEV_FN += 1; }
        // Keep the frame mapped only for the duration of the read.
        if caps::frame_map(f, e::SELF_VSPACE, ECAM_SCAN_VA, e::CAP_READ_WRITE, 0).is_err() {
            continue;
        }
        let va = ECAM_SCAN_VA;
        let id = ecam_r32(va, 0x00);
        let vendor = (id & 0xffff) as u16;
        let device = (id >> 16) as u16;
        if vendor == 0x1af4 {
            let d = device as u32;
            // PCI device id -> virtio DeviceID (same mapping as
            // virtio-core::pci::virtio_device_type): modern 0x1040+d;
            // transitional: 0x1000=net, 0x1001=blk, 0x1002=balloon,
            // 0x1003=console, 0x1005=rng.
            let did = if d >= 0x1040 && d < 0x1080 { d - 0x1040 }
                      else if d == 0x1000 { 1 }
                      else if d == 0x1001 { 2 }
                      else if d == 0x1002 { 5 }
                      else if d == 0x1003 { 3 }
                      else if d == 0x1005 { 4 }
                      else { 0 };
            if did != 0 && PCI_N < devs.len() && PCI_N < 16 {
                // Enable memory space + bus master.
                let cmd = ecam_r32(va, 0x04) & 0xffff;
                ecam_w32(va, 0x04, cmd | 0x6);
                let mut ent = PciVirtioDev { did: did as u8, bus, dev, func, ecam: f, bars: [[0; 8]; 6], bar_pages: [0; 6] };
                let mut i = 0usize;
                while i < 6 {
                    let off = 0x10 + (i as u32) * 4;
                    let raw = ecam_r32(va, off);
                    if raw & 1 != 0 { i += 1; continue; } // I/O BAR
                    let is64 = (raw >> 1) & 0x3 == 2;
                    let lo = (raw & !0xf) as u64;
                    let hi = if is64 { (ecam_r32(va, off + 4) as u64) << 32 } else { 0 };
                    let base = lo | hi;
                    if base != 0 && base != 0xffff_ffff_ffff_ffff {
                        ecam_w32(va, off, 0xffff_ffff);
                        let sz = ecam_r32(va, off) & !0xf;
                        ecam_w32(va, off, base as u32);
                        let size = if sz == 0 { 0x1000 } else { ((!sz as u64) + 1).min(0x10000) };
                        let pages = core::cmp::min(8u64, core::cmp::max(1u64, size / 0x1000));
                        let mut k = 0u64;
                        while k < pages {
                            let bpa = base + k * 0x1000;
                            let ni = nbarpage[PCI_N] as usize;
                            if ni < 32 && nw < bar_want.len() {
                                bar_want[nw] = (bpa, PCI_N as u16, i as u8, k as u8);
                                nw += 1;
                                dev_bar_idx[PCI_N][ni] = (bpa, (i as u8) << 4 | k as u8);
                                nbarpage[PCI_N] = (ni + 1) as u8;
                            }
                            k += 1;
                        }
                        ent.bar_pages[i] = pages as u8;
                    }
                    i += if is64 { 2 } else { 1 };
                }
                devs[PCI_N] = ent;
                // Do NOT keep the scan frame in the table for reuse by the driver
                // yet; we keep `f` alive in devs[].ecam (must not delete).
                PCI_N += 1;
            }
        }
        let _ = e::frame_unmap(f);
        if vendor != 0x1af4 {
            let _ = e::cnode_delete(f, e::ROOT_DEPTH as u64);
            // Remove it from the cache table too (keep frames for virtio funcs only).
            if DEV_FN > 0 && DEV_FRAMES[DEV_FN - 1].1 == f { DEV_FN -= 1; }
        }
    }
    // Allocate BAR page frames in ascending PA order (device untyped free
    // index walks forward), then fill each device's bars.
    for i in 1..nw {
        let x = bar_want[i]; let mut j = i;
        while j > 0 && bar_want[j - 1].0 > x.0 { bar_want[j] = bar_want[j - 1]; j -= 1; }
        bar_want[j] = x;
    }
    for i in 0..nw { let _ = dev_frame(bar_want[i].0); }
    for di in 0..PCI_N {
        for ni in 0..(nbarpage[di] as usize) {
            let (pa, tag) = dev_bar_idx[di][ni];
            let bi = (tag >> 4) as usize;
            let k = (tag & 0xf) as usize;
            for fi in 0..DEV_FN {
                if DEV_FRAMES[fi].0 == (pa & !0xfff) {
                    devs[di].bars[bi][k] = DEV_FRAMES[fi].1;
                    break;
                }
            }
        }
        PCI_DEVS[di] = devs[di];
    }
}

/// Find the PCI device record for virtio DeviceID `did`.
unsafe fn pci_device(did: u8) -> Option<*const PciVirtioDev> {
    for i in 0..PCI_N {
        if PCI_DEVS[i].did == did { return Some(&raw const PCI_DEVS[i]); }
    }
    None
}

/// Grant the PCI transport of device `did` to a child CNode: ECAM page at
/// startup cap 4, BAR page Frames at cap 5..; returns the number of caps
/// appended (0 when no PCI device of that did).
unsafe fn grant_pci_caps(did: u8, cnode: u64, granted: &mut [u64], ngranted: &mut usize, base_slot: u64) -> bool {
    {
        let dev = match pci_device(did) { Some(d) => d, None => return false };
        let dev = &*dev;
        // ECAM: this function's own 4 KiB config page Frame.
        let ecam_page = dev.ecam;
        if ecam_page == 0 { return false; }
        let mut slot = base_slot;
        let _ = e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, ecam_page, e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        if *ngranted < granted.len() { granted[*ngranted] = slot; *ngranted += 1; }
        slot += 1;
        for bi in 0..6usize {
            let n = dev.bar_pages[bi] as usize;
            for k in 0..n {
                let f = dev.bars[bi][k];
                if f == 0 { continue; }
                let _ = e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, f, e::ROOT_DEPTH as u64,
                                      e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
                if *ngranted < granted.len() { granted[*ngranted] = slot; *ngranted += 1; }
                slot += 1;
            }
        }
        true
    }
}

/// Allocate a Frame of `size_bits` from the RAM untyped into a free init CNode
/// slot; returns the slot.
fn alloc_init_frame(size_bits: u64) -> Option<u64> {
    {
        // seL4 has only 4 KiB (12), 2 MiB (21) and 1 GiB (30) Frame objects.
        // Larger arenas (e.g. displayd's 9 MiB for 1024x768x32 x3) are built
        // from several 2 MiB Frames declared as repeated `alloc_frame` caps.
        // Never silently hand out a 4 KiB Frame for an unsupported size.
        #[cfg(target_arch = "x86_64")]
        let ty = match size_bits { 12 => e::OT_X86_4K, 21 => e::OT_X86_LARGE_PAGE, 30 => e::OT_X64_HUGE_PAGE, _ => return None };
        #[cfg(target_arch = "aarch64")]
        let ty = match size_bits { 12 => e::OT_ARM_SMALL_PAGE, 21 => e::OT_ARM_LARGE_PAGE, 30 => e::OT_ARM_HUGE_PAGE, _ => return None };
        #[cfg(target_arch = "riscv64")]
        let ty = match size_bits { 12 => e::OT_RISCV_4K_PAGE, 21 => e::OT_RISCV_MEGA_PAGE, 30 => e::OT_RISCV_GIGA_PAGE, _ => return None };
        let slot = caps::alloc_slot();
        if !ram_retype(ty, size_bits, slot) { return None; }
        Some(slot)
    }
}

/// Boot RAM untyped slot (largest non-device untyped), kept for callers that
/// only need a source cap.
#[allow(dead_code)]
fn ram_untyped_slot() -> Option<u64> {
    unsafe {
        let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
        let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
        let mut best = None;
        let mut best_bits = 0u64;
        for i in 0..cnt {
            let (_, bits, dev) = e::bootinfo_untyped_desc(i as usize);
            if !dev && bits > best_bits { best_bits = bits; best = Some(start + i); }
        }
        best
    }
}

/// Retype one object from the first boot RAM untyped with enough free space.
/// seL4 tracks the used prefix (free_index) per untyped capability, so a
/// retype into an exhausted untyped fails with NotEnoughMemory; try the other
/// RAM untypeds in descending size order instead of failing the service.
///
/// While a service is being spawned `caps::active_untyped()` names that
/// service's arena untyped; all objects then come from the arena (so a
/// restart can reclaim them all with one `CNode_Revoke`).
fn ram_retype(ty: u64, size_bits: u64, dest_slot: u64) -> bool {
    unsafe {
        let arena = caps::active_untyped();
        if arena != 0 {
            return e::untyped_retype(arena, ty, size_bits, e::SELF_CNODE, 0, 0, dest_slot, 1).is_ok();
        }
        let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
        let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
        let mut tried = [false; 64];
        loop {
            let mut pick = 0u64;
            let mut pick_bits = 0u64;
            for i in 0..cnt.min(64) {
                if tried[i as usize] { continue; }
                let (_, bits, dev) = e::bootinfo_untyped_desc(i as usize);
                if dev || bits < size_bits || bits <= pick_bits { continue; }
                pick_bits = bits; pick = i;
            }
            if pick_bits == 0 { return false; }
            tried[pick as usize] = true;
            let ut = start + pick;
            if e::untyped_retype(ut, ty, size_bits, e::SELF_CNODE, 0, 0, dest_slot, 1).is_ok() {
                return true;
            }
        }
    }
}

fn rd64(va: usize, off: usize) -> u64 {
    unsafe { core::ptr::read_volatile((va + off) as *const u64) }
}
fn rd32(va: usize, off: usize) -> u32 {
    unsafe { core::ptr::read_volatile((va + off) as *const u32) }
}

/// One provided-interface endpoint created by init for a service.
#[derive(Clone, Copy)]
struct IfaceEp {
    kind: u16,
    ep_slot: u64,
}

struct Svc<'a> {
    name: &'a [u8],
    entry: u64,
    #[allow(dead_code)]
    image_len: usize,
    argv: &'a [u8],
    argv_len: usize,
    env: &'a [u8],
    env_len: usize,
    caps: &'a [u64],
    sc_budget: u64,
    sc_period: u64,
    priority: u8,
    image_hash: u64,
    image_len64: u64,
    rootfs_hash: u64,
    rootfs_len: u64,
    restart: u8,
}

/// Parse the manifest header. Only the single current format (`EASYSVM3`)
/// is accepted; the old v1/v2 formats are retired.
fn parse(va: usize) -> Option<(usize, u64, bool)> {
    if rd64(va, 0) == manifest::MAGIC {
        Some((rd64(va, 8) as usize, rd64(va, 16), true))
    } else {
        None
    }
}

/// Write a decimal number to the console.
fn put_num(mut v: u64) {
    let mut buf = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { buf[0] = b'0'; n = 1; }
    while v > 0 { buf[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(buf[n]); }
}

fn service(va: usize, i: usize) -> (Svc<'static>, u32) {
    let mn = unsafe { MANIFEST_N.min(MAX_SVC) };
    if i >= mn {
        let di = i - mn;
        if di < MAX_DYN {
            return unsafe { (dyn_svc(di), 0) };
        }
    }
    let (base, rb) = (manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3, manifest::RECORD_BYTES_V3);
    let _ = rb;
    let name_off = rd32(va, base) as usize;
    let name_len = rd32(va, base + 4) as usize;
    let entry = rd64(va, base + 16);
    let img_len = rd32(va, base + 28) as usize;
    let argv_off = rd32(va, base + 32) as usize;
    let cap_off = rd32(va, base + 36) as usize;
    let cap_n = rd32(va, base + 40) as usize;
    let provides = rd32(va, base + 44);
    let p = va as *const u8;
    let s = unsafe {
        {
            let ver_off = rd32(va, base + 48) as usize;
            let ver_len = rd32(va, base + 52) as usize;
            let deps_off = rd32(va, base + 56) as usize;
            let deps_len = rd32(va, base + 60) as usize;
            let _ver = core::slice::from_raw_parts(p.add(ver_off), ver_len);
            let _deps = core::slice::from_raw_parts(p.add(deps_off), deps_len);
            let env_off = rd32(va, base + 96) as usize;
            let env_len = rd32(va, base + 100) as usize;
            // argv and env are laid out consecutively in build_v3 (argv then env)
            let argv_len = if env_off > argv_off { env_off - argv_off } else { 0 };
            Svc {
                name: core::slice::from_raw_parts(p.add(name_off), name_len),
                entry,
                image_len: img_len,
                argv: core::slice::from_raw_parts(p.add(argv_off), argv_len),
                argv_len,
                env: core::slice::from_raw_parts(p.add(env_off), env_len),
                env_len,
                caps: core::slice::from_raw_parts(p.add(cap_off) as *const u64, cap_n),
                sc_budget: rd64(va, base + 64),
                sc_period: rd64(va, base + 72),
                priority: rd32(va, base + 80) as u8,
                image_hash: rd64(va, base + 88),
                image_len64: rd64(va, base + 104),
                rootfs_hash: rd64(va, base + 112),
                rootfs_len: rd64(va, base + 120),
                restart: rd32(va, base + 84) as u8,
            }
        }
    };
    (s, provides)
}

/// Scratch VA where init maps the OP_APPLY_OVERRIDE startup-strings Frame.
#[cfg(target_arch = "riscv64")]
#[allow(dead_code)]
#[allow(dead_code)]
const OVR_VA: u64 = 0x3F_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
#[allow(dead_code)]
const OVR_VA: u64 = 0x90_0000_0000;

#[cfg(target_arch = "riscv64")]
const STORE_BUF_VA: u64 = 0x36_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const STORE_BUF_VA: u64 = 0x7500_0000_0000;
/// Per-service BootInfo page VA (read-only in the child VSpace).
#[cfg(target_arch = "riscv64")]
const CHILD_BOOTINFO_VA: u64 = 0x37_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CHILD_BOOTINFO_VA: u64 = 0x87_0000_0000;

/// Map a frame cap into init's VSpace at a scratch VA, run `f` with the VA,
/// then unmap the copy (the original cap stays for the child).
#[allow(dead_code)]
unsafe fn with_frame_map(cap: u64, va: u64, write: bool, f: impl FnOnce(u64)) -> bool {
    let copy = caps::alloc_slot();
    let rights = if write { e::CAP_READ | e::CAP_WRITE } else { e::CAP_READ };
    if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, cap, e::ROOT_DEPTH as u64,
                     rights, e::SELF_CNODE).is_err() { return false; }
    let map_rights = if write { e::CAP_READ_WRITE } else { e::CAP_READ };
    if caps::frame_map(copy, e::SELF_VSPACE, va, map_rights, 0).is_err() {
        let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
        return false;
    }
    f(va);
    let _ = e::frame_unmap(copy);
    let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
    true
}

/// ELF64 header fields needed for PT_LOAD loading (read from the first 4 KiB
/// of the image, which init already has on the disk header path).
#[derive(Clone, Copy)]
struct ElfHdr {
    phoff: usize,
    phentsize: usize,
    phnum: usize,
}

fn elf_header(hdr: &[u8]) -> Option<ElfHdr> {
    if hdr.len() < 64 || &hdr[0..4] != b"\x7fELF" { return None; }
    let g16 = |o: usize| u16::from_le_bytes([hdr[o], hdr[o + 1]]) as usize;
    let g64 = |o: usize| -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&hdr[o..o + 8]);
        u64::from_le_bytes(b)
    };
    let phoff = g64(0x20) as usize;
    let phentsize = g16(0x36);
    let phnum = g16(0x38);
    if phoff == 0 || phentsize < 56 || phnum == 0 { return None; }
    Some(ElfHdr { phoff, phentsize, phnum })
}

/// One PT_LOAD program header.
#[derive(Clone, Copy)]
struct Phdr {
    off: usize,
    vaddr: u64,
    filesz: usize,
    memsz: usize,
}

fn phdr_at(ph: &[u8]) -> Option<Phdr> {
    if ph.len() < 56 { return None; }
    let g32 = |o: usize| u32::from_le_bytes([ph[o], ph[o + 1], ph[o + 2], ph[o + 3]]) as u64;
    let g64 = |o: usize| -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&ph[o..o + 8]);
        u64::from_le_bytes(b)
    };
    if g32(0) != 1 { return None; } // PT_LOAD
    let off = g64(8) as usize;
    let vaddr = g64(16);
    let filesz = g64(32) as usize;
    let memsz = g64(40) as usize;
    if memsz < filesz { return None; }
    Some(Phdr { off, vaddr, filesz, memsz })
}

/// Read `buf.len()` bytes of the service ELF at file offset `off` from the
/// disk content store (arbitrary offset/length; the ContentStore handles
/// block-aligned bulk runs and sub-block head/tail bytes).
unsafe fn read_img(dev: &mut easy_virtio::VirtioBlk, cs: &easy_svc::store::ContentStore,
                   hash: u64, off: usize, buf: &mut [u8]) -> bool {
    if buf.is_empty() { return true; }
    cs.read(dev, hash, off, buf).ok() == Some(buf.len())
}

/// Highest byte offset relative to `IMAGE_BASE` of any PT_LOAD segment.
/// Only the program header table (and header) is read from the disk; the
/// service image is not staged contiguously in init.
unsafe fn elf_span_end(dev: &mut easy_virtio::VirtioBlk, cs: &easy_svc::store::ContentStore,
                       hash: u64, image_len: usize, eh: &ElfHdr) -> Option<usize> {
    let mut pht = [0u8; 4096];
    let need = eh.phnum.checked_mul(eh.phentsize)?;
    let mut max_end = 0usize;
    let mut loaded = 0usize;
    let mut got = 0usize;
    while got < need.min(pht.len()) {
        let ph_off = eh.phoff + got;
        if ph_off >= image_len { return None; }
        let want = (need - got).min(pht.len() - got).min(image_len - ph_off);
        if !read_img(dev, cs, hash, ph_off, &mut pht[got..got + want]) { return None; }
        got += want;
    }
    let mut i = 0usize;
    while i < eh.phnum {
        let off = i * eh.phentsize;
        if off + 56 <= got {
            if let Some(p) = phdr_at(&pht[off..off + eh.phentsize.min(got - off)]) {
                if p.off + p.filesz > image_len { return None; }
                let rel = p.vaddr.checked_sub(loader::IMAGE_BASE)? as usize;
                let end = rel.checked_add(p.memsz)?;
                if end > max_end { max_end = end; }
                loaded += 1;
            }
        }
        i += 1;
    }
    if loaded == 0 { return None; }
    Some(max_end.max(1))
}

fn fail_at(tag: u8) -> Option<u64> {
    e::console_write(b"[init] spawn fail@");
    e::console_put(tag);
    e::console_write(b"\n");
    None
}

/// Largest declared `CAP_UNTYPED(bits)` a service may request (issue #11).
const MAX_DECLARED_UT_BITS: u32 = 31;

/// Choose the object-arena untyped size (bits) for a service: the service
/// root CNode (2 MiB), stack (2 MiB), default child untyped (1 MiB) and small
/// objects need ~8 MiB, plus the clean image working copies and every declared
/// `alloc_frame` cap. Declared `CAP_UNTYPED` child untypeds are carved from
/// init's permanent boot untyped (outside the arena — issue #11), so they are
/// not counted here; this keeps a service's arena small and reclaimable even
/// when its pool untyped is 256/512 MiB.
fn arena_bits_for(svc: &Svc, img_frames: usize) -> Option<u32> {
    // Base: CNode (2 MiB) + stack (2 MiB) + default child untyped (1 MiB) +
    // small objects + power-of-two alignment padding.
    let mut need: u64 = 10 << 20;
    // Two sets of 2 MiB image frames: fresh working frames mapped into the
    // child, copied from the persistent clean frames (which live outside the
    // arena so a restart can reuse them).
    need = need.saturating_add((img_frames as u64).saturating_mul(4 << 20));
    for &cap in svc.caps {
        if cap & startup::CAP_ALLOC_FRAME != 0 {
            let bits = (cap & 0xff) as u32;
            if bits >= 40 { return None; }
            need = need.saturating_add(1u64 << bits);
        } else if cap & (CAP_UNTYPED | CAP_DMA_UNTYPED) != 0 {
            let bits = (cap & 0xff) as u32;
            if bits > MAX_DECLARED_UT_BITS { return None; }
        }
    }
    let mut bits = MIN_ARENA_BITS;
    while (1u64 << bits) < need && bits < MAX_ARENA_BITS { bits += 1; }
    if (1u64 << bits) < need { return None; }
    Some(bits)
}

/// Retype a declared child untyped of `bits` from init's permanent boot RAM
/// untyped (outside any service arena), at any power-of-two aligned address;
/// seL4 `Untyped_Retype` only requires physical alignment, not offset 0.
unsafe fn alloc_init_untyped(bits: u64) -> Option<u64> {
    let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
    let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
    let mut tried = [false; 64];
    loop {
        let mut pick = 0u64;
        let mut pick_bits = 0u64;
        for i in 0..cnt.min(64) {
            if tried[i as usize] { continue; }
            let (_, b, is_dev) = e::bootinfo_untyped_desc(i as usize);
            if is_dev || b < bits || b <= pick_bits { continue; }
            pick_bits = b; pick = i;
        }
        if pick_bits == 0 { return None; }
        tried[pick as usize] = true;
        let slot = caps::alloc_slot();
        if e::untyped_retype(start + pick, e::OT_UNTYPED, bits, e::SELF_CNODE, 0, 0, slot, 1).is_ok() {
            return Some(slot);
        }
        let _ = e::cnode_delete(slot, e::ROOT_DEPTH as u64);
    }
}

/// Allocate a 2 MiB image frame from init's permanent boot untyped (outside
/// any service arena) so it survives service restarts.
unsafe fn alloc_perm_image_frame() -> Option<u64> {
    let saved = caps::active_untyped();
    caps::set_active_untyped(0);
    let r = alloc_init_frame(21);
    caps::set_active_untyped(saved);
    r
}

/// Load a service's ELF from the disk content store into persistent "clean"
/// 2 MiB image frames (kept in init's CNode, never mapped into a service), so
/// a restarted service is reloaded without touching the disk (owned by
/// `store` after boot). Returns true when every image frame was loaded.
unsafe fn load_clean_image(
    dev: &mut easy_virtio::VirtioBlk, cs: &easy_svc::store::ContentStore,
    svc: &Svc, idx: usize,
) -> bool {
    let hash = svc.image_hash;
    let ilen = svc.image_len64 as usize;
    let mut hdr = [0u8; 64];
    if ilen < 64 || !read_img(dev, cs, hash, 0, &mut hdr) { return false; }
    let eh = match elf_header(&hdr) { Some(v) => v, None => return false };
    let span = match elf_span_end(dev, cs, hash, ilen, &eh) { Some(v) => v, None => return false };
    let fsz = loader::IMAGE_FRAME_SIZE as usize;
    let frames = ((span + fsz - 1) / fsz).max(1);
    if frames > MAX_SVC_IMG { return false; }
    let mut slots = [0u64; MAX_SVC_IMG];
    let mut copies = [0u64; MAX_SVC_IMG];
    for i in 0..frames {
        let slot = match alloc_perm_image_frame() { Some(s) => s, None => return false };
        let copy = caps::alloc_slot();
        if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, slot, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return false; }
        let va = IMG_LOAD_VA + (i as u64) * fsz as u64;
        if caps::frame_map(copy, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
            let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
            return false;
        }
        core::ptr::write_bytes(va as *mut u8, 0, fsz);
        slots[i] = slot;
        copies[i] = copy;
    }
    let mut pht = [0u8; 8192];
    let mut nph = 0usize;
    let mut nloaded = 0usize;
    while nph < eh.phnum {
        let ph_file_off = eh.phoff + nph * eh.phentsize;
        if ph_file_off >= ilen { break; }
        let want = eh.phentsize.min(56).min(ilen - ph_file_off).min(pht.len() - nph * 56);
        if want < 56 || !read_img(dev, cs, hash, ph_file_off, &mut pht[nph * 56..nph * 56 + 56]) { break; }
        if let Some(p) = phdr_at(&pht[nph * 56..nph * 56 + 56]) {
            if p.filesz > 0 {
                let rel = match p.vaddr.checked_sub(loader::IMAGE_BASE) {
                    Some(r) if (r as usize) + p.memsz <= span => r as usize,
                    _ => break,
                };
                let mut done = 0usize;
                while done < p.filesz {
                    let m = (p.filesz - done).min(32 * 1024);
                    let dst = (IMG_LOAD_VA as usize + rel + done) as *mut u8;
                    let slice = core::slice::from_raw_parts_mut(dst, m);
                    if !read_img(dev, cs, hash, p.off + done, slice) { break; }
                    done += m;
                }
            }
            nloaded += 1;
        }
        nph += 1;
    }
    for i in 0..frames {
        let _ = e::frame_unmap(copies[i]);
        let _ = e::cnode_delete(copies[i], e::ROOT_DEPTH as u64);
    }
    if nloaded == 0 { return false; }
    SVC_ST[idx].img_n = frames as u16;
    SVC_ST[idx].img_frames = frames as u16;
    let mut k = 0;
    while k < frames {
        SVC_ST[idx].img_slots[k] = slots[k];
        k += 1;
    }
    true
}

/// Revoke every object carved from the service's arena: the service's VSpace,
/// CNode, TCB, SchedContext, image/stack/arena Frames and PageTables are all
/// MDB descendants of the arena untyped cap, so one `CNode_Revoke` destroys
/// them and resets the arena free index. Permanent caps (request endpoint,
/// Reply object, interface caps, device untypeds) and declared RAM untyped
/// pools (carved from init's boot untyped, issue #11) live outside the arena
/// and survive; each declared pool cap copy is deleted separately.
unsafe fn reclaim_service(idx: usize) {
    if idx >= MAX_SVC { return; }
    let a = SVC_ST[idx].arena;
    if a != 0 {
        let _ = e::cnode_revoke(a, e::ROOT_DEPTH as u64);
    }
    // Declared child untypeds are carved from init's permanent boot untyped
    // (outside the arena so large pools are not arena-sized, issue #11); revoke
    // each one explicitly so its descendants and free index are released
    // before respawn.
    for k in 0..SVC_ST[idx].ut_n as usize {
        let s = SVC_ST[idx].ut_slots[k];
        if s != 0 {
            // The child cap lives in the child's CNode; init's slot holds a
            // copy. Delete init's copy (and any remaining children through it
            // is handled by the child's own destruction path).
            let _ = e::cnode_delete(s, e::ROOT_DEPTH as u64);
            SVC_ST[idx].ut_slots[k] = 0;
        }
    }
    SVC_ST[idx].ut_n = 0;
    SVC_ST[idx].tcb = 0;
    SVC_ST[idx].cnode = 0;
    SVC_ST[idx].present = false;
}

/// True when a service's object arena contains live descendants (cleared on
/// reclaim). Used by tests via OP_SERVICE_INFO? Not needed.
/// Hardware counter frequency (Hz) for the `CTR_HZ` startup env (D: user-space
/// time from the hardware counter; no kernel clock page). x86_64: BootInfo
/// extra chunk id 5 (X86_TSC_FREQ, u32 MHz); aarch64: CNTFRQ_EL0; riscv64: 10 MHz.
/// Compact implementation: the QEMU microvm initrd sits just below the ACPI
/// tables at the top of RAM, so init's binary size must stay small.
unsafe fn ctr_hz() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let bi = e::bootinfo_ptr();
        if bi == 0 { return 0; }
        let p = (bi + e::BI_EXTRA_OFFSET as u64) as *const u8;
        // seL4/x86 extra chunk order: mmap (1224), acpi rsdp (52) -> TSC freq
        // header at 1276, u32 MHz at 1292.
        if core::ptr::read_volatile(p.add(1276) as *const u64) == 5 {
            return (core::ptr::read_volatile(p.add(1292) as *const u32) as u64) * 1_000_000;
        }
        0
    }
    #[cfg(target_arch = "aarch64")]
    {
        let v: u64;
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) v, options(nostack));
        v
    }
    #[cfg(target_arch = "riscv64")]
    {
        // seL4 TIMER_FREQUENCY comes from the platform DTS timebase-frequency;
        // init has the kernel's BootInfo FDT chunk (id 6) so parse the same
        // /cpus/timebase-frequency property, falling back to the QEMU virt
        // 10 MHz timebase.
        const FDT_CHUNK: u64 = 6;
        let bi = e::bootinfo_ptr();
        if bi != 0 {
            let p = (bi + e::BI_EXTRA_OFFSET as u64) as *const u8;
            let total = e::bi(e::BI_EXTRA_LEN) as usize;
            let mut off = 0usize;
            while off + 16 <= total {
                let id = core::ptr::read_volatile(p.add(off) as *const u64);
                let len = core::ptr::read_volatile(p.add(off + 8) as *const u64) as usize;
                if len < 16 || off + len > total { break; }
                if id == FDT_CHUNK && len > 16 + 8 {
                    let f = p.add(off + 16);
                    let be32 = |q: *const u8| -> u32 {
                        u32::from_be_bytes([core::ptr::read_volatile(q), core::ptr::read_volatile(q.add(1)),
                                            core::ptr::read_volatile(q.add(2)), core::ptr::read_volatile(q.add(3))])
                    };
                    if be32(f) == 0xd00d_feed {
                        let fsz = be32(f.add(4)) as usize;
                        let rsv = be32(f.add(16)) as usize;
                        let strings = f.add(be32(f.add(12)) as usize);
                        let mut q = f.add(rsv);
                        let end = f.add(fsz.min(len - 16));
                        while q < end {
                            let tok = be32(q); q = q.add(4);
                            if tok == 1 { let mut l = 0; while core::ptr::read_volatile(q.add(l)) != 0 { l += 1; } q = q.add((l + 1 + 3) & !3); }
                            else if tok == 3 {
                                let plen = be32(q) as usize; let no = be32(q.add(4)) as usize; q = q.add(8);
                                let val = q; q = q.add((plen + 3) & !3);
                                let np = strings.add(no);
                                let mut nl = 0; while core::ptr::read_volatile(np.add(nl)) != 0 { nl += 1; }
                                let nm = core::slice::from_raw_parts(np, nl);
                                if nm == b"timebase-frequency" && plen >= 4 {
                                    let v = be32(val) as u64;
                                    if v != 0 { return v; }
                                }
                            } else if tok == 9 { break; }
                        }
                    }
                }
                off += len;
            }
        }
        10_000_000
    }
}

fn spawn_inner(svc: &Svc, ifaces: &[IfaceEp; 32], nifaces: usize, idx: usize) -> Option<u64> {
    unsafe {
        let img_frames = SVC_ST[idx].img_n as usize;
        if img_frames == 0 || img_frames > MAX_SVC_IMG { return fail_at(b'2'); }
        let arena_bits = match arena_bits_for(svc, img_frames) { Some(b) => b, None => {
            return fail_at(b'1');
        } };
        let arena_slot = if SVC_ST[idx].arena == 0 {
            let slot = caps::alloc_slot();
            if !ram_retype(e::OT_UNTYPED, arena_bits as u64, slot) { return fail_at(b'3'); }
            SVC_ST[idx].arena = slot;
            SVC_ST[idx].arena_bits = arena_bits;
            slot
        } else {
            SVC_ST[idx].arena
        };
        // Route every object this spawn creates to the service's arena.
        caps::set_active_untyped(arena_slot);

        // Declared RAM untypeds: `CAP_UNTYPED` pools are carved from init's
        // permanent boot untyped (outside the service arena — issue #11) so
        // they survive restarts and are not capped by the arena size. A
        // `CAP_DMA_UNTYPED` DMA arena (issue #18) is carved from the service
        // ARENA instead: its 4 KiB Frames are retyped by the driver from the
        // same untyped that `ensure_leaf_tables` uses for its page tables, so
        // the arena's size must cover both; CNode_Revoke on the arena then
        // reclaims the DMA Frames with the service on restart.
        let mut declared_ut = [0u64; MAX_SVC];
        SVC_ST[idx].ut_n = 0;
        for (i, &cap) in svc.caps.iter().enumerate() {
            if i >= declared_ut.len() { break; }
            let is_dma = cap & CAP_DMA_UNTYPED != 0;
            if cap & (CAP_UNTYPED | CAP_DMA_UNTYPED) == 0 { continue; }
            let bits = cap & 0xff;
            let _ = is_dma;
            match alloc_init_untyped(bits) {
                Some(uslot) => {
                    declared_ut[i] = uslot;
                    if (SVC_ST[idx].ut_n as usize) < 8 {
                        let k = SVC_ST[idx].ut_n as usize;
                        SVC_ST[idx].ut_slots[k] = uslot;
                        SVC_ST[idx].ut_n += 1;
                    }
                }
                None => {
                    e::console_write(b"[init] untyped retype failed for "); e::console_write(svc.name); e::console_write(b"\n");
                }
            }
        }

        // Stack frame first: a 2 MiB frame needs 2 MiB-aligned arena space, so
        // carve it right after the declared untypeds.
        #[cfg(target_arch = "x86_64")]
        let (fty, fsize) = (e::OT_X86_LARGE_PAGE, 21u64);
        #[cfg(target_arch = "aarch64")]
        let (fty, fsize) = (e::OT_ARM_LARGE_PAGE, 21u64);
        #[cfg(target_arch = "riscv64")]
        let (fty, fsize) = (e::OT_RISCV_MEGA_PAGE, 21u64);
        let alloc_frame = |ty: u64, bits: u64| -> Option<u64> {
            let slot = caps::alloc_slot();
            if ram_retype(ty, bits, slot) { Some(slot) } else { None }
        };
        let stack = match alloc_frame(fty, fsize) { Some(v) => v, None => return fail_at(b'4') };
        // Two sets of 2 MiB working image frames at the start as well.
        let img_work = {
            let mut w = [0u64; MAX_SVC_IMG];
            let mut ok = true;
            for i in 0..img_frames {
                match alloc_frame(fty, fsize) { Some(v) => w[i] = v, None => { ok = false; break; } }
            }
            if !ok { return fail_at(b'3'); }
            w
        };

        // New VSpace root (per-arch object type).
        #[cfg(target_arch = "x86_64")]
        let (vty, vsize) = (e::OT_X64_PML4, 12u64);
        #[cfg(target_arch = "aarch64")]
        let (vty, vsize) = (e::OT_ARM_VSPACE, 12u64);
        #[cfg(target_arch = "riscv64")]
        let (vty, vsize) = (e::OT_RISCV_PAGE_TABLE, 0u64);
        // seL4: a VSpace root cap must be assigned an ASID (ASIDPoolAssign) before
        // it can be derived/copied or installed in a TCB (isValidVTableRoot).
        let vspace = match caps::create_vspace(vty, vsize) { Ok(v) => v, Err(_) => return fail_at(b'1') };

        // Root CNode (65536 slots) for the child. seL4's root CNode cap carries
        // the guard that makes 64-bit CPtrs resolve directly into the table
        // (guard_size = 64 - radix, guard = 0). The same guard must be on the
        // cap installed at the child's InitThreadCNode slot so receiveCNode =
        // SELF_CNODE resolves with depth 64 (seL4 CNode lookup is guard-aware).
        let cnode = match caps::create(e::OT_CAP_TABLE, CHILD_CNODE_DEPTH) { Ok(v) => v, Err(_) => return fail_at(b'2') };
        let cnode_guarded = caps::alloc_slot();
        let guard_data = (64u64 - CHILD_CNODE_DEPTH) & 0x3f;
        if e::cnode_mint(cnode_guarded, e::ROOT_DEPTH as u64, e::SELF_CNODE,
                         cnode, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT,
                         guard_data, e::SELF_CNODE).is_err() { return fail_at(b'2'); }

        if caps::frame_map(stack, vspace, loader::STACK_BASE, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'6'); }

        // Copy the clean persistent image frames into the fresh arena working
        // frames mapped into the child VSpace at IMAGE_BASE + i*2MiB.
        let fsz = loader::IMAGE_FRAME_SIZE;
        for i in 0..img_frames {
            let img = img_work[i];
            let clean = SVC_ST[idx].img_slots[i];
            let off = (i as u64) * fsz;
            let cc = caps::alloc_slot();
            if e::cnode_copy(cc, e::ROOT_DEPTH as u64, e::SELF_CNODE, clean, e::ROOT_DEPTH as u64,
                             e::CAP_READ, e::SELF_CNODE).is_err() { return fail_at(b'j'); }
            if caps::frame_map(cc, e::SELF_VSPACE, CLEAN_VA + off, e::CAP_READ, 0).is_err() { return fail_at(b'j'); }
            let wc = caps::alloc_slot();
            if e::cnode_copy(wc, e::ROOT_DEPTH as u64, e::SELF_CNODE, img, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'j'); }
            if caps::frame_map(wc, e::SELF_VSPACE, WORK_TMP_VA + off, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'j'); }
            core::ptr::copy_nonoverlapping((CLEAN_VA + off) as *const u8, (WORK_TMP_VA + off) as *mut u8, fsz as usize);
            let _ = e::frame_unmap(wc);
            let _ = e::cnode_delete(wc, e::ROOT_DEPTH as u64);
            let _ = e::frame_unmap(cc);
            let _ = e::cnode_delete(cc, e::ROOT_DEPTH as u64);
            if caps::frame_map(img, vspace, loader::IMAGE_BASE + off, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'5'); }
        }

        // TCB + SC (from the arena).
        let tcb = match caps::create(e::OT_TCB, 0) { Ok(v) => v, Err(_) => return fail_at(b'8') };
        // seL4 fixed root-CNode slots for every spawned thread:
        //   1 = InitThreadTCB, 2 = InitThreadCNode, 3 = InitThreadVSpace,
        //   10 = InitThreadIPCBuffer. Without these a service cannot reference
        // its own VSpace/CSpace (e.g. Page_Map with SELF_VSPACE).
        let _ = e::cnode_copy(1, CHILD_CNODE_DEPTH, e::SELF_CNODE, tcb, e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        let _ = e::cnode_copy(2, CHILD_CNODE_DEPTH, e::SELF_CNODE, cnode_guarded, e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        let _ = e::cnode_copy(3, CHILD_CNODE_DEPTH, e::SELF_CNODE, vspace, e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        let sc = match caps::create(e::OT_SCHED_CONTEXT, 7) { Ok(v) => v, Err(_) => return fail_at(b'9') };
        let ipb = match caps::create_frame() { Ok(v) => v, Err(_) => return fail_at(b'A') };
        let _ = e::cnode_copy(10, CHILD_CNODE_DEPTH, e::SELF_CNODE, ipb, e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        // Child fixed slots for dynamic object management (seL4 mechanisms):
        //   slot 6  = InitThreadASIDPool (copy of init's pool, so child can
        //             ASIDPoolAssign freshly retyped VSpaces)
        //   slot 13 = SchedControl cap (child configures SCs for its own child
        //             TCBs; BootInfo.BI_SCHEDCONTROL points here)
        //   slot 14 = InitThreadSC (child's own SC capability)
        //   slot 15 = RAM untyped cap carved from the service arena; its
        //             BootInfo untyped range is [15,16) so easy-svc::caps
        //             `boot_untyped`/`create` operate on the child's own memory.
        let _ = e::cnode_copy(6, CHILD_CNODE_DEPTH, e::SELF_CNODE, e::ASIDPOOL_SLOT,
                              e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        let _ = e::cnode_copy(14, CHILD_CNODE_DEPTH, e::SELF_CNODE, sc,
                              e::ROOT_DEPTH as u64,
                              e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        let init_schedctl = e::bi(e::BI_SCHEDCONTROL);
        if init_schedctl != 0 {
            let _ = e::cnode_copy(13, CHILD_CNODE_DEPTH, e::SELF_CNODE, init_schedctl,
                                  e::ROOT_DEPTH as u64,
                                  e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        }
        // Every child needs a RAM untyped: seL4 Page_Map no longer allocates
        // intermediate page tables implicitly, so the service must retype
        // PageTable objects itself (`easy_svc::caps::frame_map`). Default to a
        // 1 MiB untyped at slot 15 (carved from the arena); a service declaring
        // `CapDecl::Untyped(bits)` gets its declared size at slot 16+i instead.
        let mut child_ut_slot: u64 = 0;
        let mut child_ut_bits: u64 = 0;
        {
            let bits = 20u64; // 1 MiB
            let uslot = caps::alloc_slot();
            if ram_retype(e::OT_UNTYPED, bits, uslot) {
                let _ = e::cnode_copy(15, CHILD_CNODE_DEPTH, e::SELF_CNODE, uslot,
                                      e::ROOT_DEPTH as u64,
                                      e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
                child_ut_slot = 15;
                child_ut_bits = bits;
            }
        }
        #[cfg(target_arch = "riscv64")]
        let ipb_va = 0x20_3000_0000u64;
        #[cfg(not(target_arch = "riscv64"))]
        let ipb_va = 0x80_3000_0000u64;
        if caps::frame_map(ipb, vspace, ipb_va, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'B'); }

        // Grant the service its declared capability list into its CNode at
        // slots 16.. . Permanent caps (own endpoint, own reply, interface
        // endpoints, device untypeds) are derived from init's own caps;
        // arena-backed requests (alloc_frame, untyped) are carved from the
        // service's arena.
        let own_ep = SVC_ST[idx].ep;
        let own_reply = SVC_ST[idx].reply;
        let mut granted = [0u64; startup::MAX_CAPS];
        let mut ngranted = 0usize;
        for (i, &cap) in svc.caps.iter().enumerate() {
            let src = if cap & CAP_OWN_EP != 0 {
                own_ep
            } else if cap & CAP_OWN_REPLY != 0 {
                own_reply
            } else if cap & CAP_IF_KIND != 0 {
                let kind = (cap & 0xffff) as u16;
                // seL4 coreland interface resolution (issue #12): providers are
                // matched by interface kind, last provider wins, and the
                // service's OWN request endpoint is excluded so an overlay
                // provider such as vfsd (which provides and consumes
                // IF_FS_OPEN) receives the lower filesystem provider listed
                // before it instead of a self-loop. Consumers of an overlay
                // (linuxserver) must be listed after it, giving the chain
                // fs-image -> vfsd -> linuxserver.
                let mut found = 0u64;
                for j in 0..nifaces {
                    if ifaces[j].kind == kind && ifaces[j].ep_slot != own_ep {
                        found = ifaces[j].ep_slot;
                    }
                }
                if found == 0 {
                    // An optional interface requirement (CAP_IF_OPTIONAL, issue
                    // #27) keeps its startup slot with a null cap (0) when no
                    // provider exists, so later declared slots keep their
                    // indices. A required interface is skipped as before.
                    if cap & easy_svc::service::CAP_IF_OPTIONAL != 0 {
                        if ngranted < granted.len() { granted[ngranted] = 0; ngranted += 1; }
                    }
                    continue;
                }
                found
            } else if cap & CAP_DEV_VIRTIO != 0 {
                let did = ((cap >> 48) & CAP_DEV_VIRTIO_ID_MASK) as u8;
                match virtio_device_frame(did) { Some(s) => s, None => {
                    e::console_write(b"[init] no virtio device "); put_num(did as u64); e::console_write(b" for "); e::console_write(svc.name); e::console_write(b"\n");
                    continue;
                } }
            } else if cap & CAP_DEV_BASE != 0 {
                match device_untyped_slot_at(cap & CAP_DEV_BASE_MASK) { Some(s) => s, None => continue }
            } else if cap & startup::CAP_ALLOC_FRAME != 0 {
                let bits = cap & 0xff;
                match alloc_init_frame(bits) { Some(s) => s, None => continue }
            } else if cap & CAP_UNTYPED != 0 || cap & CAP_DMA_UNTYPED != 0 {
                let bits = cap & 0xff;
                let uslot = if i < declared_ut.len() && declared_ut[i] != 0 {
                    declared_ut[i]
                } else {
                    let u = caps::alloc_slot();
                    if !ram_retype(e::OT_UNTYPED, bits, u) { continue; }
                    u
                };
                // A declared `CAP_UNTYPED` pool becomes the service's BootInfo
                // untyped (object creation source). A `CAP_DMA_UNTYPED` DMA
                // arena is deliberately NOT the BootInfo untyped: the driver
                // consumes its pages as 4 KiB DMA Frames, while object
                // creation (page tables, VSpace, endpoints...) must keep using
                // the service's arena untyped (child slot 15).
                if cap & CAP_UNTYPED != 0 && child_ut_slot == 15 {
                    child_ut_slot = 16 + i as u64; child_ut_bits = bits;
                }
                uslot
            } else if cap & CAP_IO_SPACE != 0 {
                // seL4 master_iospace_cap (root CNode slot 8): only present
                // when the kernel found a DMAR IOMMU (DMAR>0). Grant a copy
                // to the DMA-domain broker; absent -> skip (no IOMMU path).
                let master = e::CAP_IO_SPACE as u64;
                if master == 0 || e::debug_cap_identify(master) != 15 { continue; }
                master
            } else { cap };
            // Zone control/admin endpoints (IF_ZONE_CTL = 13, IF_ZONE_ADMIN_CTL = 23):
            // mint the same provider endpoint with a distinct badge (1 = zone-ctl,
            // 2 = zone-admin-ctl) so `zoned` can tell an admin caller from a plain
            // zone service by the sender badge (seL4 endpoint badge).
            let zone_badge = if cap & CAP_IF_KIND != 0 {
                match (cap & 0xffff) as u16 { 13 => 1u64, 23 => 2u64, _ => 0 }
            } else { 0 };
            if zone_badge != 0 {
                let _ = e::cnode_mint(16 + i as u64, CHILD_CNODE_DEPTH,
                                      e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                                      e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT,
                                      zone_badge, cnode);
            } else {
                let _ = e::cnode_copy(16 + i as u64, CHILD_CNODE_DEPTH,
                                      e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                                      e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
            }
            if ngranted < granted.len() { granted[ngranted] = 16 + i as u64; ngranted += 1; }
        }

        // Startup cap index where the appended (non-declared) caps begin: the
        // number of declared caps ACTUALLY granted (io_space is skipped when
        // no DMAR IOMMU exists), captured before the platform append block.
        let mut plat_cap_base = ngranted as u64;
        let _ = &mut plat_cap_base;
        // Platform mechanism service: the device inventory frames are granted
        // to `platform` (fixed child slots 64..) so drivers obtain their MMIO
        // Frame from it via IF_PLATFORM OP_DEVICE_BY_ID instead of init
        // wiring frames directly. They are appended to the startup cap list
        // after the service's declared caps.
        if svc.name == b"platformd" {
            let mut k = 0usize;
            for v in 0..VIRTIO_N {
                if k >= 32 || ngranted >= granted.len() { break; }
                let frame = VIRTIO_DEVS[v].frame;
                if frame == 0 { continue; }
                let slot = 64 + k as u64;
                if e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, frame,
                                 e::ROOT_DEPTH as u64,
                                 e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode).is_ok() {
                    granted[ngranted] = slot;
                    ngranted += 1;
                    k += 1;
                }
            }
            // Optional PCI ECAM config-space page (issue #17): on x86 the
            // platform ECAM window starts at 0xe000_0000; if a device untyped
            // covers it, retype one 4 KiB Frame from it and grant it after the
            // virtio device frames. platform reads `ECAM_BASE` to map it.
            #[cfg(target_arch = "x86_64")]
            {
                // Grant the 4 KiB ECAM config-space Frame retyped at boot
                // (covers bus 0 device 0 function 0). platform maps it at
                // ECAM_VA and serves OP_PCI_ENUM/OP_PCI_READ for that window.
                if k < 32 && ngranted < granted.len() && ECAM_FRAME != 0 {
                    let slot = 64 + k as u64;
                    if e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, ECAM_FRAME,
                                     e::ROOT_DEPTH as u64,
                                     e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode).is_ok() {
                        granted[ngranted] = slot;
                        ngranted += 1;
                        k += 1;
                    }
                }
            }
            // ACPI discovery + power management (issue #19): the ACPI tables
            // live in a small reserved region at the top of RAM (QEMU microvm:
            // 0x3fffc000..0x40000000, 4 pages) and the hw-reduced ACPI GED
            // reset/sleep registers in page 0xfea0_0000. init retypes those
            // pages as 4 KiB Frames from their device untypeds (the ACPI
            // region untyped is page-granular: retyping its pages in order
            // yields them) and grants the Frames to `platform`, which maps
            // them read/write. `ACPI_RSDP_PA` / `ACPI_ROOT_PA` / `ACPI_TABLE_BASE`
            // / `GED_BASE` env tell platform the physical addresses.
            #[cfg(target_arch = "x86_64")]
            {
                let (rsdp_pa, root_pa) = acpi_discover();
                ACPI_RSDP_PA = rsdp_pa;
                ACPI_ROOT_PA = root_pa;
                if rsdp_pa != 0 && root_pa != 0 {
                    // ACPI table region: use the device untyped that actually
                    // contains the XSDT/RSDT (issue #23: with the kernel
                    // reserving the ACPI pages the untyped is page-granular at
                    // 0x3ffff000, not a 16 KiB block at 0x3fffc000). Retype its
                    // pages in order starting at the untyped base and pass both
                    // the base and the exact granted page count to platform
                    // (ACPI_TABLE_BASE / ACPI_TABLE_PAGES) so the mapping and
                    // map_va() agree on the window.
                    let mut table_base = 0u64;
                    let mut n_pages = 0u64;
                    let mut acpi_ut = 0u64;
                    if let Some(ut) = device_untyped_slot_at(root_pa) {
                        acpi_ut = ut;
                        let (ustart, uend) = e::bootinfo_region(e::BI_UNTYPED);
                        let _ = ustart;
                        for i in 0..(uend.saturating_sub(e::bootinfo_region(e::BI_UNTYPED).0)).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64) {
                            let (base, bits, dev) = e::bootinfo_untyped_desc(i as usize);
                            if dev && bits >= 12 && bits < 64 && base <= root_pa && root_pa < base + (1u64 << bits) {
                                table_base = base;
                                let pages = (1u64 << bits) >> 12;
                                n_pages = if pages > 8 { 8 } else { pages };
                                break;
                            }
                        }
                    }
                    if table_base != 0 && n_pages > 0 {
                        ACPI_TABLE_BASE = table_base;
                        let mut granted_pages = 0u64;
                        for _ in 0..n_pages {
                            if k >= 32 || ngranted >= granted.len() { break; }
                            if let Ok(fr) = caps::create_frame_from(acpi_ut) {
                                let slot = 64 + k as u64;
                                if e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, fr,
                                                 e::ROOT_DEPTH as u64,
                                                 e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode).is_ok() {
                                    granted[ngranted] = slot;
                                    ngranted += 1;
                                    k += 1;
                                    granted_pages += 1;
                                }
                            }
                        }
                        ACPI_TABLE_PAGES = granted_pages;
                    }
                    // GED register page (hw-reduced ACPI reset/sleep).
                    if k < 32 && ngranted < granted.len() {
                        if let Some(ut) = device_untyped_slot_at(0xfea0_0000) {
                            if let Ok(fr) = caps::create_frame_from(ut) {
                                let slot = 64 + k as u64;
                                if e::cnode_copy(slot, CHILD_CNODE_DEPTH, e::SELF_CNODE, fr,
                                                 e::ROOT_DEPTH as u64,
                                                 e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode).is_ok() {
                                    granted[ngranted] = slot;
                                    ngranted += 1;
                                    k += 1;
                                    let _ = k;
                                    ACPI_GED_FRAME_GRANTED = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        // virtio-pci transport (q35 / i440fx): when this service is a virtio
        // driver and no virtio-mmio device of its DeviceID was found (or the
        // machine has PCI virtio devices), append the ECAM page (cap[4]) and
        // the BAR page Frames (cap[5..]) after the declared caps. easy-virtio
        // detects this layout by the presence of the ECAM frame at cap[4].
        {
            let did = svc_virtio_did(svc.name);
            if did != 0 && PCI_N > 0 && virtio_device_frame(did).is_none() {
                let base_slot = 16 + svc.caps.len() as u64;
                VIRTIO_PCI_RID = 0;
                if grant_pci_caps(did, cnode, &mut granted, &mut ngranted, base_slot) {
                    if let Some(d) = pci_device(did) {
                        let d = &*d;
                        // bus 0: rid = dev<<3 | fn
                        VIRTIO_PCI_RID = ((d.bus as u64) << 8) | ((d.dev as u64) << 3) | (d.func as u64 & 7);
                    }
                    // Tell the driver its DeviceID for PCI discovery? The
                    // driver already knows its did (calls easy_virtio::init(did)).
                }
            }
        }

        // Startup page frame: argv/env/cap list. argv[0] is always the service
        // name; argv[1..] come from the manifest, followed by NUL-separated env.
        let sp = match caps::create_frame() { Ok(v) => v, Err(_) => return fail_at(b'C') };
        #[cfg(target_arch = "riscv64")]
        let sp_va = 0x38_0000_1000u64;
        #[cfg(not(target_arch = "riscv64"))]
        let sp_va = 0x7400_0000_1000u64;
        let sp_copy = caps::alloc_slot();
        if e::cnode_copy(sp_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, sp, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'D'); }
        if caps::frame_map(sp_copy, e::SELF_VSPACE, sp_va, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'D'); }
        let page = core::slice::from_raw_parts_mut(sp_va as *mut u8, 4096);
        // Runtime configuration overlay (OP_APPLY_OVERRIDE) replaces the
        // manifest argv/env for this service when set; otherwise the preset
        // `service.ncl` values from the manifest are used.
        let (argv_buf, argv_len, env_buf, env_len): (&[u8], usize, &[u8], usize) =
            if OVR_HAS[idx] && (OVR_ARGV_LEN[idx] != 0 || OVR_ENV_LEN[idx] != 0) {
                (&OVR_ARGV[idx][..OVR_ARGV_LEN[idx] as usize], OVR_ARGV_LEN[idx] as usize,
                 &OVR_ENV[idx][..OVR_ENV_LEN[idx] as usize], OVR_ENV_LEN[idx] as usize)
            } else {
                (svc.argv, svc.argv_len, svc.env, svc.env_len)
            };
        let mut args: [&[u8]; 33] = [&[]; 33];
        args[0] = svc.name;
        let mut nargs = 1usize;
        let mut p = 0usize;
        while p < argv_len && nargs < 33 {
            let st = p;
            while p < argv_len && argv_buf[p] != 0 { p += 1; }
            if p > st { args[nargs] = &argv_buf[st..p]; nargs += 1; }
            p += 1;
        }
        let mut envs: [&[u8]; 32] = [&[]; 32];
        let mut nenv = 0usize;
        let mut q = 0usize;
        while q < env_len && nenv < 32 {
            let st = q;
            while q < env_len && env_buf[q] != 0 { q += 1; }
            if q > st { envs[nenv] = &env_buf[st..q]; nenv += 1; }
            q += 1;
        }
        // Restart generation env (`SVC_RESTART=<n>`), appended on respawn so a
        // restarted service can tell its first start from a recovery start.
        let mut rst_buf = [0u8; 32];
        if SVC_ST[idx].restarts > 0 {
            let mut n = 0usize;
            for &b in initctl::RESTART_ENV_KEY { rst_buf[n] = b; n += 1; }
            let mut digits = [0u8; 12];
            let mut nd = 0usize;
            let mut v = SVC_ST[idx].restarts as u64;
            if v == 0 { digits[0] = b'0'; nd = 1; }
            while v > 0 { digits[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
            while nd > 0 { nd -= 1; rst_buf[n] = digits[nd]; n += 1; }
            rst_buf[n] = 0; n += 1;
            if nenv < 32 { envs[nenv] = &rst_buf[..n]; nenv += 1; }
        }
        // Rootfs blob descriptor (content-store hash/len) is passed as env so
        // the fs service reads it on demand through the store server.
        let mut rfs_buf = [0u8; 96];
        let mut rfs_len = 0usize;
        let mut rlen_buf = [0u8; 48];
        let mut rlen_len = 0usize;
        // Platform inventory service: describe the scanned virtio devices as
        // a startup env (did:window_off,...). The MMIO Frame caps are not
        // forwarded yet (drivers still receive them directly from init).
        let mut plat_buf = [0u8; 256];
        let mut plat_len = 0usize;
        #[allow(unused_variables, unused_mut)]
        let mut ecam_env_buf = [0u8; 96];
        #[allow(unused_variables, unused_mut)]
        let mut acpi_rsdp_buf = [0u8; 96];
        #[allow(unused_variables, unused_mut)]
        let mut acpi_root_buf = [0u8; 96];
        #[allow(unused_variables, unused_mut)]
        let mut acpi_table_buf = [0u8; 96];
        #[allow(unused_variables, unused_mut)]
        let mut acpi_pages_buf = [0u8; 32];
        #[allow(unused_variables, unused_mut)]
        let mut acpi_ged_buf = [0u8; 96];
        let mut cap_base_buf = [0u8; 48];
        #[allow(unused_variables, unused_mut)]
        let mut pci_rids_buf = [0u8; 128];
        if svc.name == b"platformd" {
            // P6.24 unified device model: always emit PLATFORM_DEVS, listing
            // every virtio-mmio window (`did:off`) AND every virtio-pci
            // function (`did:p<rid>`) in one inventory.
            let mut put = |b: u8, len: &mut usize| { if *len < plat_buf.len() { plat_buf[*len] = b; *len += 1; } };
            // PCI requester ids of the virtio functions this machine has
            // (inventory for the DMA-domain broker: platform only mints
            // IOSpace caps for these — P1.4 least privilege).
            #[cfg(target_arch = "x86_64")]
            if PCI_N > 0 && nenv < 32 {
                let rb = &mut pci_rids_buf;
                let mut n = 0usize;
                for &c in b"PLATFORM_PCI_RIDS=" { rb[n] = c; n += 1; }
                let mut first = true;
                for i in 0..PCI_N {
                    let rid = ((PCI_DEVS[i].bus as u64) << 8) | ((PCI_DEVS[i].dev as u64) << 3) | (PCI_DEVS[i].func as u64 & 7);
                    if !first { rb[n] = b','; n += 1; }
                    first = false;
                    let mut d = [0u8; 4]; let mut nd = 0usize; let mut v = rid;
                    if v == 0 { d[0] = b'0'; nd = 1; }
                    while v > 0 { d[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
                    while nd > 0 { nd -= 1; rb[n] = d[nd]; n += 1; }
                }
                rb[n] = 0; n += 1;
                envs[nenv] = &rb[..n];
                nenv += 1;
            }
            // Tell platform at which startup cap index the appended
            // (non-declared) caps begin: the declared cap count (io_space is
            // present only when a DMAR IOMMU exists, so this varies).
            {
                let mut n = 0usize;
                for &b in b"PLATFORM_CAP_BASE=" { cap_base_buf[n] = b; n += 1; }
                // Startup-page cap index where appended caps begin: all
                // declared caps are granted first (own_ep, own_reply,
                // interfaces, io_space ...), then the appended ones.
                let mut v = plat_cap_base;
                if v == 0 { cap_base_buf[n] = b'0'; n += 1; }
                let mut d = [0u8; 8]; let mut nd = 0usize;
                while v > 0 { d[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
                while nd > 0 { nd -= 1; cap_base_buf[n] = d[nd]; n += 1; }
                cap_base_buf[n] = 0; n += 1;
                if nenv < 32 { envs[nenv] = &cap_base_buf[..n]; nenv += 1; }
            }
            {
                let mut first = true;
                for &b in b"PLATFORM_DEVS=" { put(b, &mut plat_len); }
                for k in 0..VIRTIO_N {
                    let d = VIRTIO_DEVS[k];
                    if d.did == 0 { continue; }
                    if !first { put(b',', &mut plat_len); }
                    first = false;
                    put_dec8(&mut put, &mut plat_len, d.did as u64);
                    put(b':', &mut plat_len);
                    put_dec32(&mut put, &mut plat_len, d.window_off);
                }
                // virtio-pci functions: `did:p<rid>` (P6.24). The PCI scan
                // runs before spawn on every arch with ECAM (P4.16), so on
                // x86 the list is identical to the mmio-only era plus PCI
                // entries; on arm/riscv it surfaces PCI functions too.
                // Skip a PCI function of a did already present on mmio (the
                // inventory prefers the mmio window for that did).
                for k in 0..PCI_N {
                    let d = PCI_DEVS[k];
                    if d.did == 0 { continue; }
                    let mut dup = false;
                    for m in 0..VIRTIO_N {
                        if VIRTIO_DEVS[m].did == d.did { dup = true; break; }
                    }
                    if dup { continue; }
                    if !first { put(b',', &mut plat_len); }
                    first = false;
                    put_dec8(&mut put, &mut plat_len, d.did as u64);
                    put(b':', &mut plat_len);
                    put(b'p', &mut plat_len);
                    let rid = ((d.bus as u64) << 8) | ((d.dev as u64) << 3) | (d.func as u64 & 7);
                    put_dec32(&mut put, &mut plat_len, rid);
                }
                put(0, &mut plat_len);
                if nenv < 32 { envs[nenv] = &plat_buf[..plat_len]; nenv += 1; }
            }
            // Tell platform the ECAM window base when one was granted: the
            // 4 KiB ECAM page is the page of dev0/fn0 (host bridge), so
            // platform reports the machine ECAM base only if that page was
            // mapped; ECAM_PAGE_PA is the physical address of the ECAM_FRAME.
            #[cfg(target_arch = "x86_64")]
            if ECAM_FRAME != 0 && nenv < 32 {
                let ecam_pa0 = e::frame_get_address(ECAM_FRAME).unwrap_or(0) & !0xfff;
                let el = put_hex_env(&mut ecam_env_buf, b"ECAM_BASE=", ecam_pa0);
                envs[nenv] = &ecam_env_buf[..el];
                nenv += 1;
            }
            // ACPI table physical addresses for platform (issue #19):
            //   ACPI_RSDP_PA=<pa>      RSDP in the BIOS area (0 = no ACPI)
            //   ACPI_TABLE_BASE=<pa>   page-aligned 16 KiB ACPI table block
            //   ACPI_GED_BASE=<pa>     GED register page (reset/sleep)
            #[cfg(target_arch = "x86_64")]
            if ACPI_RSDP_PA != 0 && nenv < 32 {
                let el = put_hex_env(&mut acpi_rsdp_buf, b"ACPI_RSDP_PA=", ACPI_RSDP_PA);
                envs[nenv] = &acpi_rsdp_buf[..el];
                nenv += 1;
                if ACPI_ROOT_PA != 0 && nenv < 32 {
                    let lr = put_hex_env(&mut acpi_root_buf, b"ACPI_ROOT_PA=", ACPI_ROOT_PA);
                    envs[nenv] = &acpi_root_buf[..lr];
                    nenv += 1;
                }
                if ACPI_TABLE_BASE != 0 && ACPI_TABLE_PAGES != 0 && nenv < 32 {
                    let l2 = put_hex_env(&mut acpi_table_buf, b"ACPI_TABLE_BASE=", ACPI_TABLE_BASE);
                    envs[nenv] = &acpi_table_buf[..l2];
                    nenv += 1;
                    if nenv < 32 {
                        let mut n = 0usize;
                        for &b in b"ACPI_TABLE_PAGES=" { acpi_pages_buf[n] = b; n += 1; }
                        let mut v = ACPI_TABLE_PAGES;
                        if v == 0 { acpi_pages_buf[n] = b'0'; n += 1; }
                        else {
                            let mut d = [0u8; 8]; let mut nd = 0usize;
                            while v > 0 { d[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
                            while nd > 0 { nd -= 1; acpi_pages_buf[n] = d[nd]; n += 1; }
                        }
                        acpi_pages_buf[n] = 0; n += 1;
                        envs[nenv] = &acpi_pages_buf[..n];
                        nenv += 1;
                    }
                }
                if ACPI_GED_FRAME_GRANTED && nenv < 32 {
                    let l3 = put_hex_env(&mut acpi_ged_buf, b"ACPI_GED_BASE=", 0xfea0_0000);
                    envs[nenv] = &acpi_ged_buf[..l3];
                    nenv += 1;
                }
            }
        }
        // PCI requester id for a virtio-pci driver (issue: virtio-pci on q35).
        let mut pci_rid_buf = [0u8; 48];
        if VIRTIO_PCI_RID != 0 && nenv < 32 {
            let mut n = 0usize;
            for &b in b"VIRTIO_PCI_RID=" { pci_rid_buf[n] = b; n += 1; }
            let mut v = VIRTIO_PCI_RID;
            let mut d = [0u8; 8]; let mut nd = 0usize;
            if v == 0 { d[0] = b'0'; nd = 1; }
            while v > 0 { d[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
            while nd > 0 { nd -= 1; pci_rid_buf[n] = d[nd]; n += 1; }
            pci_rid_buf[n] = 0; n += 1;
            envs[nenv] = &pci_rid_buf[..n];
            nenv += 1;
        }
        if svc.rootfs_hash != 0 {
            let mut put = |s: &[u8]| { for &b in s { if rfs_len < rfs_buf.len() { rfs_buf[rfs_len] = b; rfs_len += 1; } } };
            put(b"ROOTFS_HASH=");
            let mut hex = [0u8; 16];
            for i in 0..16 { let n = ((svc.rootfs_hash >> (60 - i * 4)) & 0xf) as u8; hex[i] = if n < 10 { b'0' + n } else { b'a' + n - 10 }; }
            put(&hex); put(b"\0");
            if nenv < 32 { envs[nenv] = &rfs_buf[..rfs_len]; nenv += 1; }
            for &b in b"ROOTFS_LEN=" { rlen_buf[rlen_len] = b; rlen_len += 1; }
            let mut digits = [0u8; 20];
            let mut nd = 0usize;
            let mut v = svc.rootfs_len;
            if v == 0 { digits[0] = b'0'; nd = 1; }
            while v > 0 { digits[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
            while nd > 0 { nd -= 1; rlen_buf[rlen_len] = digits[nd]; rlen_len += 1; }
            rlen_buf[rlen_len] = 0; rlen_len += 1;
            if nenv < 32 { envs[nenv] = &rlen_buf[..rlen_len]; nenv += 1; }
        }
        // D: append CTR_HZ=<Hz> as the LAST env entry (service code that
        // indexes env[0] keeps working; easyrt::clock reads it for user time).
        let mut ctr_buf = [0u8; 48];
        {
            let hz = ctr_hz();
            let mut n = 0usize;
            for &b in b"CTR_HZ=" { ctr_buf[n] = b; n += 1; }
            let mut digits = [0u8; 20];
            let mut nd = 0usize;
            let mut v = hz;
            if v == 0 { digits[0] = b'0'; nd = 1; }
            while v > 0 { digits[nd] = b'0' + (v % 10) as u8; nd += 1; v /= 10; }
            while nd > 0 { nd -= 1; ctr_buf[n] = digits[nd]; n += 1; }
            ctr_buf[n] = 0; n += 1;
            if nenv < 32 { envs[nenv] = &ctr_buf[..n]; nenv += 1; }
        }
        startup::build(page, &args[..nargs], &envs[..nenv], &granted[..ngranted]);
        let _ = e::frame_unmap(sp_copy);
        if caps::frame_map(sp, vspace, startup::STARTUP_VA, e::CAP_READ, 0).is_err() { return fail_at(b'E'); }

        // seL4 child BootInfo page (read-only): at minimum BI_IPC_BUFFER so
        // the service runtime (easyrt) binds its IPC buffer. The page is
        // mapped at CHILD_BOOTINFO_VA and its VA is passed in rdi.
        let bi_frame = match caps::create_frame() { Ok(v) => v, Err(_) => return fail_at(b'J') };
        let bi_copy = caps::alloc_slot();
        if e::cnode_copy(bi_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, bi_frame, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'K'); }
        if caps::frame_map(bi_copy, e::SELF_VSPACE, STORE_BUF_VA + 0x1000, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'L'); }
        {
            let page = core::slice::from_raw_parts_mut((STORE_BUF_VA + 0x1000) as *mut u8, 4096);
            for b in page.iter_mut() { *b = 0; }
            let mut put = |idx: usize, v: u64| {
                page[idx * 8..idx * 8 + 8].copy_from_slice(&v.to_le_bytes());
            };
            put(e::BI_IPC_BUFFER, ipb_va);
            put(e::BI_SCHEDCONTROL, 13);
            put(e::BI_SCHEDCONTROL + 1, 14);
            if child_ut_slot != 0 {
                put(e::BI_UNTYPED, child_ut_slot);
                put(e::BI_UNTYPED + 1, child_ut_slot + 1);
                put(e::BI_UNTYPED_LIST, 0);
                put(e::BI_UNTYPED_LIST + 1, child_ut_bits);
            } else {
                put(e::BI_UNTYPED, 0);
                put(e::BI_UNTYPED + 1, 0);
            }
        }
        let _ = e::frame_unmap(bi_copy);
        let _ = e::cnode_delete(bi_copy, e::ROOT_DEPTH as u64);
        if caps::frame_map(bi_frame, vspace, CHILD_BOOTINFO_VA, e::CAP_READ, 0).is_err() { return fail_at(b'M'); }

        // Configure TCB: CSpace, VSpace, IPC buffer, scheduling params.
        if e::tcb_configure(tcb, cnode_guarded, 0, vspace, 0, ipb_va, ipb).is_err() { return fail_at(b'F'); }
        let budget = if OVR_HAS[idx] && OVR_BUDGET[idx] != 0 { OVR_BUDGET[idx] }
                     else if svc.sc_budget == 0 { 100 } else { svc.sc_budget };
        let period = if OVR_HAS[idx] && OVR_PERIOD[idx] != 0 { OVR_PERIOD[idx] }
                     else if svc.sc_period == 0 { 100 } else { svc.sc_period };
        let prio = if OVR_HAS[idx] && OVR_PRIO[idx] != 0 { OVR_PRIO[idx] as u64 }
                   else if svc.priority == 0 { 100 } else { svc.priority as u64 };
        let _ = caps::configure_sc(sc, budget, period);
        // Install the badged fault-endpoint cap into the TCB (seL4
        // TCB_SetSchedParams fault-handler extra cap): a faulting service
        // delivers its seL4 fault to init's shared supervisor endpoint.
        let fault_cap = SVC_ST[idx].fault_cap;
        if e::tcb_set_sched_params(tcb, e::SELF_TCB, prio, prio, sc, fault_cap).is_err() { return fail_at(b'G'); }
        let sp_top = loader::STACK_BASE + loader::STACK_SIZE - 16;
        // seL4 UserContext register order is architecture-specific:
        //   x86_64:  [FaultIP, RSP, RFLAGS, ..., RDI(capReg)]  (9 words)
        //   aarch64: [FaultIP, SP_EL0, SPSR, x0(capReg)]       (4 words)
        //   riscv64: [FaultIP, ra, sp, gp, s0..s11, a0(capReg)] (17 words)
        // The child's cap register carries the BootInfo VA.
        #[cfg(target_arch = "x86_64")]
        let init_regs: [u64; 9] = [svc.entry, sp_top, 0x202, 0, 0, 0, 0, 0, CHILD_BOOTINFO_VA];
        #[cfg(target_arch = "aarch64")]
        let init_regs: [u64; 4] = [svc.entry, sp_top, 0, CHILD_BOOTINFO_VA];
        #[cfg(target_arch = "riscv64")]
        let init_regs: [u64; 17] = {
            let mut r = [0u64; 17];
            r[0] = svc.entry; // FaultIP (mepc)
            r[1] = 0;         // ra
            r[2] = sp_top;    // sp
            r[3] = 0;         // gp
            r[16] = CHILD_BOOTINFO_VA; // a0
            r
        };
        if e::tcb_write_registers(tcb, false, init_regs.len() as u64, &init_regs).is_err() { return fail_at(b'H'); }
        if e::tcb_resume(tcb).is_err() { return fail_at(b'I'); }
        SVC_ST[idx].tcb = tcb;
        // Store the unguarded CNode cap: CNode_* invocations from init use
        // depth CHILD_CNODE_DEPTH (16) with no guard, exactly like the
        // startup cnode_copy calls above. (cnode_guarded, guard 48, is only
        // installed in the child's InitThreadCNode slot and TCB config.)
        SVC_ST[idx].cnode = cnode;
        SVC_ST[idx].present = true;
        Some(tcb)
    }
}

/// Spawn (or respawn) service `idx` from the active manifest, always clearing
/// the arena routing afterwards so init's own allocations use boot untypeds.
fn spawn_svc(svc: &Svc, ifaces: &[IfaceEp; 32], nifaces: usize, idx: usize) -> Option<u64> {
    unsafe {
        caps::reset_slot_allocator(INIT_SLOT_BASE);
        let r = spawn_inner(svc, ifaces, nifaces, idx);
        caps::set_active_untyped(0);
        caps::reset_slot_allocator(INIT_SLOT_BASE);
        r
    }
}

/// Reclaim and respawn service `idx` from the active manifest (fault
/// supervision or OP_RESTART). Restarts use the persistent clean image frames
/// and the same permanent endpoint/Reply/interface caps.
unsafe fn restart_service(idx: usize) -> bool { restart_service_d(idx, true) }

/// Internal restart with cascade control: `cascade=true` (OP_RESTART / fault
/// supervisor) also restarts dependents after the respawn; cascade restarts
/// of dependents pass false to avoid re-walking the graph.
unsafe fn restart_service_d(idx: usize, cascade: bool) -> bool {
    if idx >= MANIFEST_N.min(MAX_SVC) { return false; }
    let (svc, _prov) = service(MANIFEST_VA as usize, idx);
    // Dynamic policy override (OP_SET_POLICY) and restart budget: a service
    // that exceeds its budget is marked unhealthy and not respawned.
    {
        let pol = SVC_POLICY[idx];
        let eff = if pol.policy != 0xff { pol.policy } else { svc.restart };
        if eff == easy_svc::service::RESTART_NEVER {
            SVC_POLICY[idx].stopped = true;
            e::console_write(b"[init] policy never: "); e::console_write(svc.name); e::console_write(b"\n");
            return false;
        }
        if SVC_ST[idx].restarts >= pol.max_restarts {
            SVC_POLICY[idx].stopped = true;
            e::console_write(b"[init] restart budget exhausted: "); e::console_write(svc.name);
            e::console_write(b" restarts="); put_num(SVC_ST[idx].restarts as u64); e::console_write(b"\n");
            return false;
        }
    }
    // Restart backoff (P0-dyn): 10 ms << restarts, capped at 200 ms, so a
    // crash loop cannot saturate the system (still tiny for QEMU tests).
    if SVC_ST[idx].restarts > 0 {
        let shift = core::cmp::min(SVC_ST[idx].restarts, 4);
        let backoff_ms = core::cmp::min(200u64, 10u64 << shift);
        let start = e::clock::now_ns() / 1_000_000;
        while e::clock::now_ns() / 1_000_000 < start + backoff_ms { e::yield_now(); }
    }
    reclaim_service(idx);
    SVC_ST[idx].restarts = SVC_ST[idx].restarts.wrapping_add(1);
    e::console_write(b"[init] restarting "); e::console_write(svc.name);
    e::console_write(b" (restarts="); put_num(SVC_ST[idx].restarts as u64); e::console_write(b")\n");
    let ifaces = IFACES;
    if spawn_svc(&svc, &ifaces, NIFACES, idx).is_some() {
        e::console_write(b"[init] restarted "); e::console_write(svc.name); e::console_write(b"\n");
        // Dependency cascade (P0-dyn): restart every running service that
        // depends on `idx` (direct or transitive) so it reconnects to the
        // fresh instance's endpoint. Depth-limited; a visited set prevents
        // cycles (the manifest enforces listing order so cycles cannot exist).
        if cascade { cascade_dependents(idx, 0); }
        true
    } else {
        e::console_write(b"[init] restart failed "); e::console_write(svc.name); e::console_write(b"\n");
        false
    }
}

/// Restart the services that depend on `idx` (P0-dyn dependency graph). Only
/// services currently present are restarted; dependents are restarted after
/// their dependency (post-order).
unsafe fn cascade_dependents(idx: usize, depth: u8) {
    if depth >= 4 { return; }
    let mut i = 0usize;
    while i < MANIFEST_N.min(MAX_SVC) {
        if i != idx && SVC_ST[i].present && depends_on(i, idx) {
            // Restart the dependent's own subtree first (its dependents),
            // then the dependent itself, via restart_service's own cascade.
            let (svc, _) = service(MANIFEST_VA as usize, i);
            let pol = SVC_POLICY[i];
            let eff = if pol.policy != 0xff { pol.policy } else { svc.restart };
            if eff != easy_svc::service::RESTART_NEVER && !SVC_POLICY[i].stopped {
                if SVC_ST[i].restarts >= pol.max_restarts {
                    SVC_POLICY[i].stopped = true;
                } else {
                    e::console_write(b"[init] cascade restart "); e::console_write(svc.name);
                    e::console_write(b" (dep "); e::console_write(svc.name); e::console_write(b")\n");
                    let _ = restart_service_d(i, false);
                }
            }
        }
        i += 1;
    }
    let _ = depth;
}

/// Reply envelope for the init control endpoint (matches `easy_svc::session::Reply`).
const REPLY_ERR_BIT: u64 = 1 << 63;
const EINVAL_ERR: u64 = 22;
const ENOENT_ERR: u64 = 2;
const ENOSPC_ERR: u64 = 28;
const ENOMEM_ERR: u64 = 12;
const ENOSYS_ERR: u64 = 38;
fn reply_err(code: u64) -> u64 { REPLY_ERR_BIT | code }
fn reply_result(r: Result<u64, u64>) -> u64 {
    match r { Ok(v) => v & !REPLY_ERR_BIT, Err(code) => reply_err(code) }
}

/// Pad `out` with zeros; returns the address to update from a decoded slice.
#[allow(dead_code)]
fn put_words(out: &mut [u64], w: &[u64]) {
    for i in 0..w.len().min(out.len()) { out[i] = w[i]; }
}

/// Dynamic spawn (issue #10): creates a new service instance on demand from
/// either an embedded ELF Frame (`SPAWN_FROM_MANIFEST` clear) or a manifest
/// service looked up by name hash (`SPAWN_FROM_MANIFEST` set), with argv/env
/// from the startup frame and granted caps from the cap words. Returns the
/// dynamic pid (slot index) or an errno.
unsafe fn dyn_spawn(words: &[u64], caps_in: &[u64], out: &mut [u64]) -> usize {
    let flags = words[0];
    let image_len = words[1] as usize;
    let name_hash_or_entry = words[2] as u64;
    let priority = if words[3] == 0 { 100 } else { words[3] };
    let budget = if words[4] == 0 { 100 } else { words[4] };
    let period = if words[5] == 0 { 100 } else { words[5] };
    let ncaps = (words[6] as usize).min(12);
    let slot = (0..MAX_DYN).find(|&i| !DYN[i].used || DYN[i].exited);
    let Some(di) = slot else { out[0] = reply_err(ENOSPC_ERR); return 1; };
    let idx = MANIFEST_N.min(MAX_SVC) + di;
    if idx >= MAX_SVC { out[0] = reply_err(ENOSPC_ERR); return 1; }
    // Reusing an exited slot: release its prior endpoint/Reply/fault caps.
    if SVC_ST[idx].ep != 0 { let _ = e::cnode_delete(SVC_ST[idx].ep, e::ROOT_DEPTH as u64); SVC_ST[idx].ep = 0; }
    if SVC_ST[idx].reply != 0 { let _ = e::cnode_delete(SVC_ST[idx].reply, e::ROOT_DEPTH as u64); SVC_ST[idx].reply = 0; }
    if SVC_ST[idx].fault_cap != 0 { let _ = e::cnode_delete(SVC_ST[idx].fault_cap, e::ROOT_DEPTH as u64); SVC_ST[idx].fault_cap = 0; }
    // Reset per-dynamic init state.
    SVC_ST[idx].restarts = 0;
    SVC_ST[idx].img_n = 0;
    // Keep SVC_ST[idx].arena: reclaim_service() revoked its children, so the
    // slot's arena untyped is empty again and can be reused; retyping a fresh
    // arena per spawn exhausted init's boot untyped after a few spawn/kill
    // cycles (zoneprobe + dynprobe).
    SVC_ST[idx].tcb = 0;
    SVC_ST[idx].present = false;
    let fs_cap = caps_in.first().copied().unwrap_or(0);
    let startup_cap = caps_in.get(1).copied().unwrap_or(0);

    let mut d = EMPTY_DYN;
    d.used = true;
    d.name_hash = name_hash_or_entry as u32;
    d.priority = priority as u8;
    d.budget = budget;
    d.period = period;
    d.ncaps = ncaps as u8;
    for i in 0..ncaps { d.caps[i] = words[7 + i]; }
    if flags & SPAWN_FROM_MANIFEST != 0 {
        // Find a manifest service by name hash.
        let mut found = usize::MAX;
        for i in 0..MANIFEST_N.min(MAX_SVC) {
            let (svc, _p) = service(MANIFEST_VA as usize, i);
            if initctl::name_hash(svc.name) == name_hash_or_entry as u32 { found = i; break; }
        }
        if found == usize::MAX {
            out[0] = reply_err(ENOENT_ERR);
            return 1;
        }
        let (svc, _p) = service(MANIFEST_VA as usize, found);
        d.image_hash = svc.image_hash;
        d.image_len = svc.image_len64;
        d.entry = svc.entry;
        // Reuse the source service's persistent image frames: mark this
        // dynamic slot's img slots as borrowed (not freed on reclaim of the
        // dynamic slot? they are init's permanent caps; delete-on-reclaim
        // would break restarts of the source — so copy the slots and never
        // reclaim-clean the image caps for borrowed ones).
        SVC_ST[idx].img_n = SVC_ST[found].img_n;
        SVC_ST[idx].img_frames = SVC_ST[found].img_frames;
        for k in 0..SVC_ST[found].img_n as usize {
            SVC_ST[idx].img_slots[k] = SVC_ST[found].img_slots[k];
        }
        if ncaps == 0 && !svc.caps.is_empty() {
            let n = svc.caps.len().min(12);
            d.ncaps = n as u8;
            for k in 0..n { d.caps[k] = svc.caps[k]; }
        }
    } else {
        // Image Frame mode: cap0 = ELF image Frame (or a single SPAWN_BLOB
        // Frame carrying the ELF image + startup strings, issue #15).
        let blob_mode = flags & initctl::SPAWN_BLOB != 0;
        let mut blob_elf_len = 0usize;
        if blob_mode {
            // Map the blob Frame and decode its header + raw ELF slice.
            if fs_cap == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
            let c = caps::alloc_slot();
            let va = if cfg!(target_arch = "riscv64") { 0x39_0000_0000u64 } else { 0x8F_0000_0000u64 };
            // The blob may be a 2 MiB Frame: create the intermediate page
            // tables under `va` before Page_Map (4 KiB Frames are unaffected).
            // A fresh VA is required: 0x8E already has a 4 KiB PT leaf from
            // the startup-strings frame, and a 2 MiB leaf conflicts with it.
            for level in 1u8..=2 {
                if let Ok(pt) = caps::create_pagetable(level) {
                    if caps::pt_map(pt, e::SELF_VSPACE, va, level).is_err() { let _ = caps::delete(pt); }
                }
            }
            if e::cnode_copy(c, e::ROOT_DEPTH as u64, e::SELF_CNODE, fs_cap, e::ROOT_DEPTH as u64,
                             e::CAP_READ, e::SELF_CNODE).is_err()
                || caps::frame_map(c, e::SELF_VSPACE, va, e::CAP_READ, 0).is_err()
            { out[0] = reply_err(EINVAL_ERR); return 1; }
            // The blob is a 2 MiB Frame (ELF + startup strings together);
            // decode over the full frame window.
            let page = core::slice::from_raw_parts(va as *const u8, 2 << 20);
            match initctl::decode_spawn_blob(page) {
                Some((elf, argv, env)) => {
                    blob_elf_len = elf.len();
                    // Copy ELF bytes to a temporary self-mapped scratch region
                    // so the normal image loader can read it via fs_cap... but
                    // fs_cap is the blob frame; instead store ELF+strings and
                    // load from the blob mapping below.
                    let an = argv.len().min(d.argv.len());
                    d.argv[..an].copy_from_slice(&argv[..an]);
                    d.argv_len = an as u16;
                    let en = env.len().min(d.env.len());
                    d.env[..en].copy_from_slice(&env[..en]);
                    d.env_len = en as u16;
                    // Remember the mapped ELF location: copy into clean frames
                    // in the image-loading loop below; the blob is mapped at
                    // `va`, ELF at offset 16.
                    let _ = (&page, blob_elf_len);
                    let _ = e::frame_unmap(c);
                    let _ = e::cnode_delete(c, e::ROOT_DEPTH as u64);
                    // Use the blob frame directly as the ELF source: the
                    // caller's image_len is the ELF length (header included);
                    // map it read-only at src_va when loading segments.
                    // (We re-map fs_cap read-only in the loader.)
                    if blob_elf_len == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
                }
                None => {
                    let _ = e::frame_unmap(c);
                    let _ = e::cnode_delete(c, e::ROOT_DEPTH as u64);
                    out[0] = reply_err(EINVAL_ERR);
                    return 1;
                }
            }
        }
        if fs_cap == 0 || (image_len == 0 && !blob_mode) { out[0] = reply_err(EINVAL_ERR); return 1; }
        // In blob mode the ELF starts at offset 16 in the blob Frame; the
        // loader maps the blob Frame at `src_va` and reads ELF at +16. We
        // implement that by keeping `image_len = blob_elf_len` and using the
        // existing loader with a source offset.
        let blob_src_off: usize = if blob_mode { 16 } else { 0 };
        let image_len = if blob_mode { blob_elf_len } else { image_len };
        let fsz = loader::IMAGE_FRAME_SIZE as usize;
        let frames = (image_len + fsz - 1) / fsz;
        if frames == 0 || frames > MAX_SVC_IMG { out[0] = reply_err(EINVAL_ERR); return 1; }
        // Copy the ELF bytes from the caller's Frame into persistent clean
        // image frames (mapped at IMG_LOAD_VA), validate the ELF header.
        let mut slots = [0u64; MAX_SVC_IMG];
        let mut ok = true;
        for i in 0..frames {
            let clean = match alloc_perm_image_frame() { Some(s) => s, None => { ok = false; break; } };
            slots[i] = clean;
            let copy = caps::alloc_slot();
            if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, clean, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { ok = false; break; }
            let va = IMG_LOAD_VA + (i as u64) * fsz as u64;
            if caps::frame_map(copy, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
                ok = false; break;
            }
            core::ptr::write_bytes(va as *mut u8, 0, fsz);
            // Map source chunk via with_frame_map? The source Frame is mapped
            // in init at a scratch VA.
            let src_copy = caps::alloc_slot();
            if e::cnode_copy(src_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, fs_cap, e::ROOT_DEPTH as u64,
                             e::CAP_READ, e::SELF_CNODE).is_err() { ok = false; break; }
            let src_va = if cfg!(target_arch = "riscv64") { 0x3A_0000_0000u64 } else { 0x8C_0000_0000u64 };
            if caps::frame_map(src_copy, e::SELF_VSPACE, src_va, e::CAP_READ, 0).is_err() {
                let _ = e::cnode_delete(src_copy, e::ROOT_DEPTH as u64);
                ok = false; break;
            }
            let n = core::cmp::min(fsz, image_len - i * fsz);
            core::ptr::copy_nonoverlapping((src_va as *const u8).add(blob_src_off), va as *mut u8, n);
            let _ = e::frame_unmap(src_copy);
            let _ = e::cnode_delete(src_copy, e::ROOT_DEPTH as u64);
            let _ = e::frame_unmap(copy);
            let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
        }
        if !ok {
            for i in 0..frames { if slots[i] != 0 { let _ = e::cnode_delete(slots[i], e::ROOT_DEPTH as u64); } }
            out[0] = reply_err(ENOMEM_ERR);
            return 1;
        }
        // Parse the ELF entry point (first 64 bytes) and load PT_LOAD
        // segments into the clean frames via IMG_LOAD_VA (writeable copy).
        let hdr_va = if cfg!(target_arch = "riscv64") { 0x3A_0000_0000u64 } else { 0x8C_0000_0000u64 };
        let hcopy = caps::alloc_slot();
        let mut entry = name_hash_or_entry;
        let hdr_ok = e::cnode_copy(hcopy, e::ROOT_DEPTH as u64, e::SELF_CNODE, slots[0], e::ROOT_DEPTH as u64,
                                   e::CAP_READ, e::SELF_CNODE).is_ok()
            && caps::frame_map(hcopy, e::SELF_VSPACE, hdr_va, e::CAP_READ, 0).is_ok();
        let mut phoff = 0usize; let mut phentsize = 0usize; let mut phnum = 0usize;
        if hdr_ok {
            // Header always starts at offset 0 of the clean frame (in blob
            // mode the ELF was copied starting at frame offset 0 by the loop).
            let h = core::slice::from_raw_parts(hdr_va as *const u8, 64);
            phoff = u64::from_le_bytes(h[0x20..0x28].try_into().unwrap()) as usize;
            phentsize = u16::from_le_bytes(h[0x36..0x38].try_into().unwrap()) as usize;
            phnum = u16::from_le_bytes(h[0x38..0x3a].try_into().unwrap()) as usize;
            if entry == 0 { entry = u64::from_le_bytes(h[0x18..0x20].try_into().unwrap()); }
            let _ = e::frame_unmap(hcopy);
        }
        let _ = e::cnode_delete(hcopy, e::ROOT_DEPTH as u64);
        if !hdr_ok || entry == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
        d.entry = entry;
        d.image_hash = 0;
        d.image_len = image_len as u64;
        SVC_ST[idx].img_n = frames as u16;
        SVC_ST[idx].img_frames = frames as u16;
        for i in 0..frames { SVC_ST[idx].img_slots[i] = slots[i]; }
        // Load segments: map each clean frame RW at IMG_LOAD_VA, read the
        // header's program headers from the source Frame (mapped read-only).
        let src_copy = caps::alloc_slot();
        let src_va = if cfg!(target_arch = "riscv64") { if blob_mode { 0x39_0000_0000u64 } else { 0x3A_0000_0000u64 } } else if blob_mode { 0x8F_0000_0000u64 } else { 0x8C_0000_0000u64 };
        if blob_mode {
            for level in 1u8..=2 {
                if let Ok(pt) = caps::create_pagetable(level) {
                    if caps::pt_map(pt, e::SELF_VSPACE, src_va, level).is_err() { let _ = caps::delete(pt); }
                }
            }
        }
        if e::cnode_copy(src_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, fs_cap, e::ROOT_DEPTH as u64,
                         e::CAP_READ, e::SELF_CNODE).is_ok()
            && caps::frame_map(src_copy, e::SELF_VSPACE, src_va, e::CAP_READ, 0).is_ok()
        {
            for i in 0..frames {
                let va = IMG_LOAD_VA + (i as u64) * fsz as u64;
                let c = caps::alloc_slot();
                if e::cnode_copy(c, e::ROOT_DEPTH as u64, e::SELF_CNODE, slots[i], e::ROOT_DEPTH as u64,
                                 e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { continue; }
                if caps::frame_map(c, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                    let _ = e::cnode_delete(c, e::ROOT_DEPTH as u64);
                    continue;
                }
                for k in 0..phnum {
                    let ph_off = phoff + k * phentsize;
                    if ph_off + 56 > image_len { break; }
                    let mut ph = [0u8; 56];
                    let src = core::slice::from_raw_parts((src_va as *const u8).add(blob_src_off), image_len);
                    ph.copy_from_slice(&src[ph_off..ph_off + 56]);
                    if u32::from_le_bytes(ph[0..4].try_into().unwrap()) != 1 { continue; }
                    let off = u64::from_le_bytes(ph[8..16].try_into().unwrap()) as usize;
                    let vaddr = u64::from_le_bytes(ph[16..24].try_into().unwrap());
                    let filesz = u64::from_le_bytes(ph[32..40].try_into().unwrap()) as usize;
                    if filesz == 0 { continue; }
                    if vaddr < loader::IMAGE_BASE { continue; }
                    let rel = (vaddr - loader::IMAGE_BASE) as usize;
                    if rel + filesz > frames * fsz || off + filesz > image_len { continue; }
                    let f0 = rel / fsz;
                    let in0 = rel % fsz;
                    let mut done = 0usize;
                    while done < filesz {
                        let abs = rel + done;
                        let fi = abs / fsz;
                        if fi >= frames { break; }
                        let dstoff = abs % fsz;
                        let seg = core::cmp::min(filesz - done, fsz - dstoff);
                        // Map destination frame writeable and copy.
                        let dv_va = if cfg!(target_arch = "riscv64") { 0x3B_0000_0000u64 } else { 0x8D_0000_0000u64 };
                        let dc = caps::alloc_slot();
                        if e::cnode_copy(dc, e::ROOT_DEPTH as u64, e::SELF_CNODE, slots[fi], e::ROOT_DEPTH as u64,
                                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
                            && caps::frame_map(dc, e::SELF_VSPACE, dv_va, e::CAP_READ_WRITE, 0).is_ok()
                        {
                            core::ptr::copy_nonoverlapping(src.as_ptr().add(off + done),
                                (dv_va as *mut u8).add(dstoff), seg);
                            let _ = e::frame_unmap(dc);
                        }
                        let _ = e::cnode_delete(dc, e::ROOT_DEPTH as u64);
                        done += seg;
                    }
                    let _ = in0; let _ = f0;
                }
                let _ = e::frame_unmap(c);
                let _ = e::cnode_delete(c, e::ROOT_DEPTH as u64);
                let _ = va;
            }
            let _ = e::frame_unmap(src_copy);
            let _ = e::cnode_delete(src_copy, e::ROOT_DEPTH as u64);
        } else {
            out[0] = reply_err(EINVAL_ERR);
            return 1;
        }
    }
    // Startup strings frame (optional): extra cap 1; with seL4's single
    // receive slot a lone transfer (manifest mode) lands in cap0, so fall back
    // to `fs_cap` when `startup_cap` is 0 and the mode has no image cap.
    if flags & SPAWN_HAS_STARTUP != 0 && flags & initctl::SPAWN_BLOB == 0 {
        let sc = if startup_cap != 0 { startup_cap }
                 else if flags & SPAWN_FROM_MANIFEST != 0 { fs_cap } else { 0 };
        if sc != 0 {
        let c = caps::alloc_slot();
        let va = if cfg!(target_arch = "riscv64") { 0x3C_0000_0000u64 } else { 0x8E_0000_0000u64 };
        if e::cnode_copy(c, e::ROOT_DEPTH as u64, e::SELF_CNODE, sc, e::ROOT_DEPTH as u64,
                         e::CAP_READ, e::SELF_CNODE).is_ok()
            && caps::frame_map(c, e::SELF_VSPACE, va, e::CAP_READ, 0).is_ok()
        {
            let page = core::slice::from_raw_parts(va as *const u8, 4096);
            if let Some((a, e)) = initctl::decode_startup_strings(page) {
                let an = a.len().min(d.argv.len());
                d.argv[..an].copy_from_slice(&a[..an]);
                d.argv_len = an as u16;
                let en = e.len().min(d.env.len());
                d.env[..en].copy_from_slice(&e[..en]);
                d.env_len = en as u16;
            }
            let _ = e::frame_unmap(c);
        }
        let _ = e::cnode_delete(c, e::ROOT_DEPTH as u64);
        }
    }
    // Per-slot permanent endpoint/Reply/fault caps for the dynamic child.
    let ep = match caps::create_endpoint_perm() { Ok(v) => v, Err(_) => { out[0] = reply_err(ENOMEM_ERR); return 1; } };
    let rep = match caps::create_reply_perm() { Ok(v) => v, Err(_) => { out[0] = reply_err(ENOMEM_ERR); return 1; } };
    let fc = caps::alloc_slot();
    if e::cnode_mint(fc, e::ROOT_DEPTH as u64, e::SELF_CNODE, FAULT_EP, e::ROOT_DEPTH as u64,
                     e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, DYN_BADGE_BASE + di as u64, e::SELF_CNODE).is_err() {
        out[0] = reply_err(ENOMEM_ERR); return 1;
    }
    SVC_ST[idx].ep = ep;
    SVC_ST[idx].reply = rep;
    SVC_ST[idx].fault_cap = fc;
    DYN[di] = d;
    DYN_N = DYN_N.max(di + 1);
    // The spawned child's cap list may reference IF_INIT_CTL; interface
    // resolution in spawn_inner scans IFACES which already has it.
    let svc = dyn_svc(di);
    let ifaces = IFACES;
    if spawn_svc(&svc, &ifaces, NIFACES, idx).is_none() {
        DYN[di] = EMPTY_DYN;
        out[0] = reply_err(ENOMEM_ERR);
        return 1;
    }
    // Return the pid as slot index (manifest_n + di) so OP_SPAWN/OP_WAIT/KILL
    // use one id space; report the local dynamic index + manifest count.
    out[0] = reply_result(Ok(idx as u64));
    1
}

/// Reclaim a dynamic slot and mark it exited.
unsafe fn dyn_kill(idx: usize) -> bool {
    let Some(di) = idx.checked_sub(MANIFEST_N.min(MAX_SVC)) else { return false; };
    if di >= MAX_DYN || !DYN[di].used { return false; }
    reclaim_service(idx);
    // Explicitly kill the child thread (arena revoke drops its objects; the
    // scheduler task is also terminated so it cannot run stale code).
    DYN[di].exited = true;
    SVC_ST[idx].present = false;
    true
}

/// Handle one `IF_INIT_CTL` request (argument in MR0, optional MR1.. in
/// `words`). Returns the reply words written to `out`.

/// Read a record field from a manifest mapped at `va`: the `i`-th record's
/// name bytes (into `buf`, up to buf.len()).
unsafe fn manifest_name(va: usize, i: usize, buf: &mut [u8]) -> usize {
    let base = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
    let name_off = rd32(va, base) as usize;
    let name_len = rd32(va, base + 4) as usize;
    let n = name_len.min(buf.len());
    let p = (va + name_off) as *const u8;
    for k in 0..n { buf[k] = core::ptr::read_volatile(p.add(k)); }
    n
}

/// Byte slice of a record's argv/env/deps from a manifest at `va`.
unsafe fn manifest_slice<'a>(va: usize, i: usize, which: u8) -> &'a [u8] {
    let base = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
    let (off, len) = match which {
        0 => (rd32(va, base + 32) as usize, rd32(va, base + 36) as usize), // argv
        1 => (rd32(va, base + 96) as usize, rd32(va, base + 100) as usize), // env
        2 => (rd32(va, base + 56) as usize, rd32(va, base + 60) as usize), // deps
        _ => (rd32(va, base + 36) as usize, rd32(va, base + 40) as usize), // caps
    };
    if which == 3 {
        // caps: count words at off
        return core::slice::from_raw_parts((va + off) as *const u8, len * 8);
    }
    core::slice::from_raw_parts((va + off) as *const u8, len)
}

/// True when two manifests' record `i` have identical activation-relevant
/// configuration (entry, image hash, argv/env, priority/sc/restart, caps).
unsafe fn manifest_record_same(old_va: usize, new_va: usize, i: usize) -> bool {
    let bo = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
    let bn = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
    let g64 = |va: usize, b: usize, o: usize| rd64(va, b + o);
    if g64(old_va, bo, 16) != g64(new_va, bn, 16) { return false; } // entry
    if g64(old_va, bo, 88) != g64(new_va, bn, 88) { return false; } // image_hash
    if rd64(old_va, bo + 104) != rd64(new_va, bn + 104) { return false; } // image_len
    if rd64(old_va, bo + 64) != rd64(new_va, bn + 64) { return false; } // sc_budget
    if rd64(old_va, bo + 72) != rd64(new_va, bn + 72) { return false; } // sc_period
    if rd32(old_va, bo + 80) != rd32(new_va, bn + 80) { return false; } // priority
    if rd32(old_va, bo + 84) != rd32(new_va, bn + 84) { return false; } // restart
    if rd32(old_va, bo + 44) != rd32(new_va, bn + 44) { return false; } // provides
    let a_o = manifest_slice(old_va, i, 0);
    let a_n = manifest_slice(new_va, i, 0);
    if a_o != a_n { return false; }
    let e_o = manifest_slice(old_va, i, 1);
    let e_n = manifest_slice(new_va, i, 1);
    if e_o != e_n { return false; }
    let c_o = manifest_slice(old_va, i, 3);
    let c_n = manifest_slice(new_va, i, 3);
    if c_o != c_n { return false; }
    true
}

/// OP_APPLY_MANIFEST: diff a candidate manifest (mapped at CAND_MANIFEST_VA)
/// against the active one and activate it. Returns the service count on
/// success, or a negative errno value on failure.
unsafe fn apply_manifest(cand_va: usize, flags: u64) -> i64 {
    let old_va = MANIFEST_VA as usize;
    let old_n = MANIFEST_N.min(MAX_SVC);
    if rd64(cand_va, 0) != manifest::MAGIC { return -22; } // EINVAL
    let new_n = rd64(cand_va, 8) as usize;
    if new_n > MAX_SVC { return -22; }
    let new_gen = rd64(cand_va, 16);
    // Validate: existing services must keep their index (same name); new
    // services may only be appended. This keeps the fault badges (idx+1) and
    // the per-index permanent caps stable without renumbering running tasks.
    let mut new_names: [[u8; 24]; MAX_SVC] = [[0; 24]; MAX_SVC];
    let mut new_nlens = [0usize; MAX_SVC];
    let mut old_names: [[u8; 24]; MAX_SVC] = [[0; 24]; MAX_SVC];
    let mut old_nlens = [0usize; MAX_SVC];
    for i in 0..new_n { new_nlens[i] = manifest_name(cand_va, i, &mut new_names[i]); }
    for i in 0..old_n { old_nlens[i] = manifest_name(old_va, i, &mut old_names[i]); }
    let k_keep = old_n.min(new_n);
    for i in 0..k_keep {
        if &old_names[i][..old_nlens[i]] != &new_names[i][..new_nlens[i]] {
            e::console_write(b"[init] apply_manifest: service order changed at "); put_num(i as u64);
            e::console_write(b"\n");
            return -22;
        }
    }
    // Removed services (old index >= new_n): kill + reclaim.
    let mut removed = 0u64;
    for i in new_n..old_n {
        if SVC_ST[i].present {
            reclaim_service(i);
            removed += 1;
        }
        // Delete the permanent caps of the removed slot so a later append can
        // reuse the index with fresh caps.
        if SVC_ST[i].ep != 0 { let _ = e::cnode_delete(SVC_ST[i].ep, e::ROOT_DEPTH as u64); SVC_ST[i].ep = 0; }
        if SVC_ST[i].reply != 0 { let _ = e::cnode_delete(SVC_ST[i].reply, e::ROOT_DEPTH as u64); SVC_ST[i].reply = 0; }
        if SVC_ST[i].fault_cap != 0 { let _ = e::cnode_delete(SVC_ST[i].fault_cap, e::ROOT_DEPTH as u64); SVC_ST[i].fault_cap = 0; }
    }
    // Added services (index >= old_n): borrow image frames from a running
    // service with the same image hash (the disk is owned by stored after
    // boot, so the image cannot be re-read from disk here).
    let mut added = 0u64;
    for j in old_n..new_n {
        let base = manifest::HEADER_BYTES + j * manifest::RECORD_BYTES_V3;
        let hash = rd64(cand_va, base + 88);
        let mut src_idx = usize::MAX;
        for i in 0..old_n {
            let bo = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
            if rd64(old_va, bo + 88) == hash && SVC_ST[i].img_n > 0 { src_idx = i; break; }
        }
        if src_idx == usize::MAX {
            e::console_write(b"[init] apply_manifest: no image for new service\n");
            return -38; // ENOSYS
        }
        let ep = match caps::create_endpoint_perm() { Ok(v) => v, Err(_) => return -12 };
        let rep = match caps::create_reply_perm() { Ok(v) => v, Err(_) => return -12 };
        let fc = caps::alloc_slot();
        if e::cnode_mint(fc, e::ROOT_DEPTH as u64, e::SELF_CNODE, FAULT_EP, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, (j as u64) + 1, e::SELF_CNODE).is_err() {
            return -12;
        }
        SVC_ST[j].ep = ep;
        SVC_ST[j].reply = rep;
        SVC_ST[j].fault_cap = fc;
        SVC_ST[j].img_n = SVC_ST[src_idx].img_n;
        SVC_ST[j].img_frames = SVC_ST[src_idx].img_frames;
        for k in 0..SVC_ST[src_idx].img_n as usize { SVC_ST[j].img_slots[k] = SVC_ST[src_idx].img_slots[k]; }
        added += 1;
    }
    // Compute which existing services changed BEFORE overwriting the active
    // manifest (compare the candidate record with the active one).
    let mut changed = [false; MAX_SVC];
    for i in 0..k_keep { changed[i] = !manifest_record_same(old_va, cand_va, i); }
    // Copy the previous manifest to PREV for rollback, then install the
    // candidate as the active manifest.
    {
        let plen = if ACTIVE_MANIFEST_LEN != 0 { ACTIVE_MANIFEST_LEN } else { 0 };
        if plen > 0 && plen <= (2 << 20) {
            core::ptr::copy_nonoverlapping(old_va as *const u8, PREV_MANIFEST_VA as *mut u8, plen);
            PREV_MANIFEST_LEN = plen;
        }
    }
    let cand_len = manifest_len(cand_va);
    if cand_len == 0 || cand_len > (2 << 20) { return -22; }
    core::ptr::copy_nonoverlapping(cand_va as *const u8, old_va as *mut u8, cand_len);
    ACTIVE_MANIFEST_LEN = cand_len;
    MANIFEST_N = new_n;
    ACTIVE_MANIFEST_GEN = new_gen;
    for i in 0..new_n.min(MAX_SVC) { resolve_deps(i); }
    // Changed services (existing index, different config) restart when the
    // restart flag is set; added services are spawned.
    let mut restarted = 0u64;
    let mut spawned = 0u64;
    for i in 0..k_keep {
        if changed[i] && (flags & initctl::APPLY_MANIFEST_RESTART) != 0 && SVC_ST[i].present {
            if restart_service_d(i, false) { restarted += 1; }
        }
    }
    for j in old_n..new_n {
        let (svc, provides) = service(old_va as usize, j);
        for k in 0..32u32 {
            if provides & (1 << k) == 0 { continue; }
            if NIFACES >= 32 { break; }
            IFACES[NIFACES] = IfaceEp { kind: k as u16, ep_slot: SVC_ST[j].ep };
            NIFACES += 1;
        }
        let ifaces = IFACES;
        if spawn_svc(&svc, &ifaces, NIFACES, j).is_some() { spawned += 1; }
    }
    e::console_write(b"[init] apply_manifest gen="); put_num(new_gen);
    e::console_write(b" services="); put_num(new_n as u64);
    e::console_write(b" added="); put_num(added);
    e::console_write(b" removed="); put_num(removed);
    e::console_write(b" restarted="); put_num(restarted);
    e::console_write(b" spawned="); put_num(spawned);
    e::console_write(b"\n");
    let _ = old_nlens;
    new_n as i64
}

/// Byte length of a manifest mapped at `va` (records + trailing data up to the
/// last referenced offset, rounded to 8). Falls back to 2 MiB when unknown.
unsafe fn manifest_len(va: usize) -> usize {
    if rd64(va, 0) != manifest::MAGIC { return 0; }
    let n = rd64(va, 8) as usize;
    let mut end = manifest::HEADER_BYTES + n.min(MAX_SVC) * manifest::RECORD_BYTES_V3;
    for i in 0..n.min(MAX_SVC) {
        let base = manifest::HEADER_BYTES + i * manifest::RECORD_BYTES_V3;
        let mut bump = |off: u32, len: u32| { let e = (off as usize).saturating_add(len as usize); if e > end { end = e; } };
        bump(rd32(va, base), rd32(va, base + 4));
        // NOTE: img_off/img_len (base+24/+28) are NOT bumped: on a disk
        // manifest the images live in the content store (img_len is the full
        // ELF length, not embedded bytes), so counting it would overstate the
        // manifest size. The manifest bytes end after the strings/caps area.
        bump(rd32(va, base + 32), rd32(va, base + 36));
        bump(rd32(va, base + 36), rd32(va, base + 40) * 8);
        bump(rd32(va, base + 48), rd32(va, base + 52));
        bump(rd32(va, base + 56), rd32(va, base + 60));
        bump(rd32(va, base + 96), rd32(va, base + 100));
    }
    (end + 7) & !7
}

/// Find the IF_STORE (kind 15) provider endpoint registered by `stored`.
unsafe fn store_ep_slot() -> u64 {
    for j in 0..NIFACES {
        if IFACES[j].kind == easy_svc::proto::IF_STORE { return IFACES[j].ep_slot; }
    }
    0
}

/// Send one IF_STORE request and return the single reply word (bit63 = err).
unsafe fn store_call(ep: u64, op: u32, words: &[u64]) -> u64 {
    let m = easy_svc::ipc::call(ep, op as u64, words, &[]);
    m.get(0)
}

/// Stage `payload` into A/B boot `slot` as `generation` through `stored`'s
/// OP_GEN_STAGE (chunked to fit init's 16-word control message).
unsafe fn stage_via_store(ep: u64, gen: u64, slot: u8, payload: &[u8]) -> bool {
    const CHUNK: usize = 11 * 8; // 5 header words + 11 data words = 16
    let total = payload.len();
    let mut off = 0usize;
    while off < total {
        let n = (total - off).min(CHUNK);
        let nw = (n + 7) / 8;
        let mut w = [0u64; 16];
        w[0] = gen; w[1] = off as u64; w[2] = total as u64; w[3] = slot as u64; w[4] = nw as u64;
        let mut b = [0u8; CHUNK];
        b[..n].copy_from_slice(&payload[off..off + n]);
        for k in 0..nw {
            w[5 + k] = u64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().unwrap());
        }
        let r = store_call(ep, easy_svc::store::OP_GEN_STAGE, &w[..5 + nw]);
        if r & (1u64 << 63) != 0 { return false; }
        off += n;
    }
    true
}

/// Write `cand_va` (EASYSVM3 bytes) as the NEXT-BOOT generation into the
/// inactive A/B slot and mark the active slot's manifest with PFLAG_SWITCH.
/// Staging goes through `stored`'s IF_STORE endpoint (OP_GEN_STAGE), because
/// the virtio-blk device is owned by `stored` after boot. The staged slot
/// becomes current only when the next boot sees the switch flag (the single
/// CRC-protected current-sector rewrite is the commit point). Returns the
/// staged generation, or a negative errno.
unsafe fn stage_next_boot_manifest(cand_va: usize) -> i64 {
    if rd64(cand_va, 0) != manifest::MAGIC { return -22; }
    let new_gen = rd64(cand_va, 16);
    let active_gen = BOOT_GEN;
    let active_slot = BOOT_SLOT;
    if new_gen <= active_gen { return -22; }
    let clen = manifest_len(cand_va);
    if clen == 0 || clen > (2 << 20) { return -22; }
    let ep = store_ep_slot();
    if ep == 0 { return -38; } // no stored service: ENOSYS
    let other = active_slot ^ 1;
    let cand = core::slice::from_raw_parts(cand_va as *const u8, clen);
    if !stage_via_store(ep, new_gen, other, cand) { return -5; }
    // Mark the ACTIVE manifest with PFLAG_SWITCH so the next boot switches to
    // the staged slot.
    let alen = ACTIVE_MANIFEST_LEN;
    if alen == 0 || alen > (2 << 20) { return -22; }
    // Stage the active manifest with PFLAG_SWITCH set (single 88-byte data
    // pieces inside the 16-word init control message; no large stack buffer —
    // init's stack is 2 MiB and a 2 MiB array would overflow it at the first
    // OP_PUBLISH_IF call when inlined into the supervisor loop).
    {
        let mut off = 0usize;
        while off < alen {
            let m = (alen - off).min(88);
            let mut bb = [0u8; 88];
            let src = core::slice::from_raw_parts(MANIFEST_VA as *const u8, alen);
            bb[..m].copy_from_slice(&src[off..off + m]);
            if off == 0 && m >= 28 {
                let mut hdr = [0u8; 32];
                hdr[..m.min(32)].copy_from_slice(&bb[..m.min(32)]);
                let f = manifest::boot_flags(&hdr) | manifest::PFLAG_SWITCH;
                manifest::set_boot_flags(&mut hdr, f);
                bb[..m.min(32)].copy_from_slice(&hdr[..m.min(32)]);
            }
            let mnw = (m + 7) / 8;
            let mut w2 = [0u64; 16];
            w2[0] = active_gen; w2[1] = off as u64; w2[2] = alen as u64;
            w2[3] = active_slot as u64; w2[4] = mnw as u64;
            for k in 0..mnw { w2[5 + k] = u64::from_le_bytes(bb[k * 8..k * 8 + 8].try_into().unwrap()); }
            let r = store_call(ep, easy_svc::store::OP_GEN_STAGE, &w2[..5 + mnw]);
            if r & (1u64 << 63) != 0 { return -5; }
            off += m;
        }
    }
    e::console_write(b"[init] manifest_boot: staged gen="); put_num(new_gen);
    e::console_write(b" slot="); put_num(other as u64);
    e::console_write(b" (switch on next boot)\n");
    new_gen as i64
}

unsafe fn handle_initctl(op: u64, words: &[u64], out: &mut [u64], caps_in: &[u64]) -> usize {
    let arg = if words.is_empty() { 0 } else { words[0] };
    match op as u32 {
        initctl::OP_PING => { out[0] = reply_result(Ok(initctl::PING_MAGIC)); 1 }
        initctl::OP_STAT => {
            let mut restarts = 0u64;
            for i in 0..MANIFEST_N.min(MAX_SVC) { restarts += SVC_ST[i].restarts as u64; }
            out[0] = reply_result(Ok(initctl::pack_stat(MANIFEST_N as u64, restarts)));
            1
        }
        initctl::OP_SERVICE_INFO => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let (svc, _prov) = service(MANIFEST_VA as usize, idx);
            out[0] = reply_result(Ok(initctl::pack_service_info(
                SVC_ST[idx].restarts as u64, svc.restart)));
            1
        }
        initctl::OP_SERVICE_NAME => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let (svc, _prov) = service(MANIFEST_VA as usize, idx);
            let n = svc.name.len().min(24);
            out[0] = reply_result(Ok(n as u64));
            let mut w = [0u8; 16];
            let k = n.min(16);
            let mut j = 0;
            while j < k { w[j] = svc.name[j]; j += 1; }
            out[1] = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            out[2] = u64::from_le_bytes([w[8], w[9], w[10], w[11], w[12], w[13], w[14], w[15]]);
            3
        }
        initctl::OP_RESTART => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) || !SVC_ST[idx].present {
                out[0] = reply_err(EINVAL_ERR); return 1;
            }
            let ok = restart_service(idx);
            out[0] = if ok { reply_result(Ok(0)) } else { reply_err(ENOSYS_ERR) };
            1
        }
        initctl::OP_SET_POLICY => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let pol = if words.len() > 1 { words[1] as u8 } else { 0xff };
            let maxr = if words.len() > 2 && words[2] != 0 { words[2] as u32 } else { initctl::DEFAULT_MAX_RESTARTS };
            SVC_POLICY[idx] = SvcPolicy { policy: pol, max_restarts: maxr, stopped: false };
            SVC_ST[idx].restarts = 0;
            e::console_write(b"[init] set_policy idx="); put_num(idx as u64);
            e::console_write(b" policy="); put_num(pol as u64);
            e::console_write(b" max="); put_num(maxr as u64); e::console_write(b"\n");
            out[0] = reply_result(Ok(0));
            1
        }
        initctl::OP_HEALTH => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let h = if SVC_POLICY[idx].stopped { 2u64 }
                    else if SVC_ST[idx].present { 0u64 }
                    else { 1u64 };
            out[0] = reply_result(Ok(h));
            1
        }
        initctl::OP_SPAWN => dyn_spawn(words, caps_in, out),
        initctl::OP_WAIT => {
            let idx = arg as usize;
            let Some(di) = idx.checked_sub(MANIFEST_N.min(MAX_SVC)) else { out[0] = reply_err(EINVAL_ERR); return 1; };
            if di >= MAX_DYN || !DYN[di].used { out[0] = reply_err(EINVAL_ERR); return 1; }
            if idx < MAX_SVC {
                if DYN[di].exited || !SVC_ST[idx].present { out[0] = reply_result(Ok(1)); }
                else if SVC_ST[idx].tcb != 0 && e::debug_cap_identify(SVC_ST[idx].tcb) == 0 {
                    // The TCB cap vanished (task exited/revoked).
                    DYN[di].exited = true; reclaim_service(idx);
                    SVC_ST[idx].present = false;
                    out[0] = reply_result(Ok(1));
                } else { out[0] = reply_result(Ok(0)); }
            } else { out[0] = reply_result(Ok(1)); }
            1
        }
        initctl::OP_KILL => {
            let idx = arg as usize;
            if !dyn_kill(idx) { out[0] = reply_err(EINVAL_ERR); return 1; }
            out[0] = reply_result(Ok(0));
            1
        }
        initctl::OP_IRQ_ISSUE => {
            // seL4 IRQControl is not derivable (deriveCap -> null): the root
            // task issues the IRQHandler on request and transfers the cap back.
            let irq = words[0];
            let flags = words[1];
            let dest = easy_svc::caps::alloc_slot();
            #[cfg(target_arch = "x86_64")]
            let res = e::irq_control_get_ioapic(dest, e::ROOT_DEPTH as u64,
                (flags >> 16) & 0xff, (flags >> 8) & 0xff, (flags >> 1) & 1,
                flags & 1, irq, e::SELF_CNODE);
            #[cfg(not(target_arch = "x86_64"))]
            let res = e::irq_control_get_trigger(irq, (flags & 1) != 0, e::SELF_CNODE,
                dest, e::ROOT_DEPTH as u64);
            if res.is_err() {
                let _ = e::cnode_delete(dest, e::ROOT_DEPTH as u64);
                out[0] = reply_err(EINVAL_ERR);
                out[1] = 0;
                1
            } else {
                out[0] = reply_result(Ok(0));
                out[1] = dest;  // transferred by the supervisor reply path
                2
            }
        }
        initctl::OP_APPLY_MANIFEST => {
            // word0 = flags, word1 = manifest byte length; extra cap 0 = Frame
            // holding the EASYSVM3 bytes. Map the Frame at CAND_MANIFEST_VA,
            // diff against the active manifest and activate.
            let flags = if !words.is_empty() { words[0] } else { 0 };
            let _mlen = if words.len() > 1 { words[1] } else { 0 };
            let fcap = caps_in.first().copied().unwrap_or(0);
            if fcap == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
            // apply_manifest must run inside the closure (the Frame mapping is
            // unmapped when with_frame_map returns).
            let mut r: i64 = -22;
            let mapped = with_frame_map(fcap, CAND_MANIFEST_VA, false, |va| {
                r = apply_manifest(va as usize, flags);
            });
            if !mapped { out[0] = reply_err(EINVAL_ERR); return 1; }
            if r < 0 { out[0] = reply_err((-r) as u64); } else { out[0] = reply_result(Ok(r as u64)); }
            1
        }
        initctl::OP_ROLLBACK_MANIFEST => {
            // Roll back to the previous manifest (PREV_MANIFEST_VA), same diff
            // semantics; word0 = flags. The candidate is copied to the scratch
            // CAND frame first: apply_manifest() saves the outgoing active
            // manifest into PREV, which would otherwise overwrite the source
            // being applied when candidate == PREV (rollback became a no-op).
            let flags = if !words.is_empty() { words[0] } else { 0 };
            if PREV_MANIFEST_LEN == 0 { out[0] = reply_err(ENOENT_ERR); return 1; }
            let n = PREV_MANIFEST_LEN.min(2 << 20);
            core::ptr::copy_nonoverlapping(PREV_MANIFEST_VA as *const u8, ROLLBACK_TMP_VA as *mut u8, n);
            let r = apply_manifest(ROLLBACK_TMP_VA as usize, flags);
            if r < 0 { out[0] = reply_err((-r) as u64); } else { out[0] = reply_result(Ok(r as u64)); }
            1
        }
        initctl::OP_PUBLISH_IF => {
            // P0-2: publish a runtime provider endpoint for interface `kind`.
            // word0 = kind, extra cap 0 = endpoint cap (installed into init's
            // receive slot). init copies it into its permanent CNode and
            // registers it in IFACES so later/restarted services resolve the
            // interface as usual.
            let kind = if words.is_empty() { 0 } else { words[0] } as u16;
            let fcap = caps_in.first().copied().unwrap_or(0);
            if kind == 0 || fcap == 0 || NIFACES >= 32 { out[0] = reply_err(EINVAL_ERR); return 1; }
            let dup = caps::alloc_slot();
            if e::cnode_copy(dup, e::ROOT_DEPTH as u64, e::SELF_CNODE, fcap, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, e::SELF_CNODE).is_err() {
                out[0] = reply_err(ENOMEM_ERR); return 1;
            }
            // Replace an existing provider of the same kind (last provider
            // wins, matching the startup resolution order).
            let mut replaced = false;
            for k in 0..NIFACES {
                if IFACES[k].kind == kind { IFACES[k].ep_slot = dup; replaced = true; break; }
            }
            if !replaced {
                IFACES[NIFACES] = IfaceEp { kind, ep_slot: dup };
                NIFACES += 1;
            }
            // Grant the published endpoint to already-running services that
            // declared this interface as a requirement: they received a null
            // cap at spawn time because the provider only became available now
            // (e.g. zoned's optional IF_RECONFIG served by linuxserver). The
            // requirement index i maps to child slot 16+i.
            for si in 0..MANIFEST_N.min(MAX_SVC) {
                if SVC_ST[si].cnode == 0 || !SVC_ST[si].present { continue; }
                let (svc2, _) = service(MANIFEST_VA as usize, si);
                for (ci, &c) in svc2.caps.iter().enumerate() {
                    if c & CAP_IF_KIND == 0 { continue; }
                    if (c & 0xffff) as u16 != kind { continue; }
                    let _ = e::cnode_copy(16 + ci as u64, CHILD_CNODE_DEPTH, e::SELF_CNODE, dup,
                                          e::ROOT_DEPTH as u64,
                                          e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT,
                                          SVC_ST[si].cnode);
                }
            }
            e::console_write(b"[init] publish_if kind="); put_num(kind as u64);
            e::console_write(b"\n");
            out[0] = reply_result(Ok(1));
            1
        }
        initctl::OP_MANIFEST_GEN => {
            out[0] = reply_result(Ok(ACTIVE_MANIFEST_GEN));
            1
        }
        initctl::OP_MANIFEST_BOOT => {
            // Stage the next-generation manifest for the NEXT boot (NixOS
            // `--boot`): the caller passes a Frame with the candidate EASYSVM3
            // bytes (generation > active). init writes it into the inactive
            // A/B slot and marks the *active* manifest with PFLAG_SWITCH so the
            // next boot commits the staged slot and boots it. Only possible
            // while init still owns the virtio-blk device (before `stored` is
            // spawned); afterwards returns ENOSYS.
            let fcap = caps_in.first().copied().unwrap_or(0);
            if fcap == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
            let mut staged: i64 = -22;
            let mapped = with_frame_map(fcap, CAND_MANIFEST_VA, false, |va| {
                staged = stage_next_boot_manifest(va as usize);
            });
            if !mapped { out[0] = reply_err(EINVAL_ERR); return 1; }
            if staged < 0 { out[0] = reply_err((-staged) as u64); }
            else { out[0] = reply_result(Ok(staged as u64)); }
            1
        }
        initctl::OP_MANIFEST_READ => {
            // Copy the active manifest bytes into the caller's Frame (extra
            // cap 0). Returns the byte length.
            let fcap = caps_in.first().copied().unwrap_or(0);
            if fcap == 0 { out[0] = reply_err(EINVAL_ERR); return 1; }
            let n = ACTIVE_MANIFEST_LEN;
            if n == 0 || n > (2 << 20) { out[0] = reply_err(EINVAL_ERR); return 1; }
            // Copy inside the closure: with_frame_map unmaps the Frame when it
            // returns, so the mapped VA is only valid inside `f`.
            let mut ok = false;
            if with_frame_map(fcap, CAND_MANIFEST_VA, true, |va| {
                core::ptr::copy_nonoverlapping(MANIFEST_VA as *const u8, va as *mut u8, n);
                ok = true;
            }) && ok {
                out[0] = reply_result(Ok(n as u64));
            } else {
                out[0] = reply_err(EINVAL_ERR);
            }
            1
        }
        initctl::OP_APPLY_OVERRIDE => {
            // Runtime configuration overlay (nix-like configuration.nix applied
            // live): word0 = service index, word1 = flags (bit0 restart),
            // word2 = priority, word3 = budget, word4 = period,
            // word5 = restart policy (0xff = keep), optional extra cap 0 =
            // startup-strings Frame ([u32 argv_len][u32 env_len][argv][env]).
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let flags = if words.len() > 1 { words[1] } else { 0 };
            let prio = if words.len() > 2 { words[2] } else { 0 };
            let budget = if words.len() > 3 { words[3] } else { 0 };
            let period = if words.len() > 4 { words[4] } else { 0 };
            let restart_pol = if words.len() > 5 { words[5] as u8 } else { 0xff };
            OVR_PRIO[idx] = prio as u8;
            OVR_BUDGET[idx] = budget;
            OVR_PERIOD[idx] = period;
            OVR_HAS[idx] = true;
            if restart_pol != 0xff {
                SVC_POLICY[idx].policy = restart_pol;
                SVC_POLICY[idx].stopped = false;
            }
            // Optional inline startup strings (no Frame capability needed):
            // word6 = argv_len, word7 = env_len, words8.. = argv bytes then
            // env bytes, packed little-endian (at most 8 words = 64 bytes).
            let al = if words.len() > 6 { words[6] as usize } else { 0 };
            let el = if words.len() > 7 { words[7] as usize } else { 0 };
            if al + el > 0 && al + el <= 64 {
                let mut sbuf = [0u8; 64];
                let mut wi = 8usize;
                let mut k = 0usize;
                while k < al + el && wi < words.len() && wi < 16 {
                    let b = words[wi].to_le_bytes();
                    let n = core::cmp::min(8, al + el - k);
                    let mut j = 0;
                    while j < n { sbuf[k + j] = b[j]; j += 1; }
                    k += n;
                    wi += 1;
                }
                let an = al.min(256);
                OVR_ARGV[idx][..an].copy_from_slice(&sbuf[..an]);
                OVR_ARGV_LEN[idx] = an as u16;
                let en = el.min(256).min(64 - al);
                OVR_ENV[idx][..en].copy_from_slice(&sbuf[al..al + en]);
                OVR_ENV_LEN[idx] = en as u16;
            }
            let _ = caps_in;
            e::console_write(b"[init] apply_override svc="); put_num(idx as u64);
            e::console_write(b" flags="); put_num(flags);
            e::console_write(b" prio="); put_num(prio);
            e::console_write(b"\n");
            let ok = if flags & initctl::OVR_RESTART != 0 {
                if SVC_ST[idx].present { restart_service(idx) } else { true }
            } else { true };
            out[0] = if ok { reply_result(Ok(0)) } else { reply_err(ENOSYS_ERR) };
            1
        }
        initctl::OP_CLEAR_OVERRIDE => {
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            OVR_HAS[idx] = false;
            OVR_ENV_LEN[idx] = 0; OVR_ARGV_LEN[idx] = 0;
            OVR_PRIO[idx] = 0; OVR_BUDGET[idx] = 0; OVR_PERIOD[idx] = 0;
            out[0] = reply_result(Ok(0));
            1
        }
        initctl::OP_DEPS => {
            // Dependency query (P0-dyn): word0 = service index -> word0 = n,
            // word1..word4 = dependency indices (8 bytes each, LE).
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let n = DEP_N[idx] as usize;
            out[0] = reply_result(Ok(n as u64));
            let mut w = [0u8; 32];
            for k in 0..n.min(initctl::MAX_DEPS) { w[k] = DEP_IDX[idx][k]; }
            for k in 0..4 { out[1 + k] = u64::from_le_bytes([w[k * 8], w[k * 8 + 1], w[k * 8 + 2], w[k * 8 + 3], w[k * 8 + 4], w[k * 8 + 5], w[k * 8 + 6], w[k * 8 + 7]]); }
            5
        }
        initctl::OP_GRANT_CAP => {
            // Dynamic capability grant (P0-dyn): word0 = service index,
            // word1 = interface kind (IF_*), word2 = destination slot in the
            // child's CSpace (must be >= 40, i.e. above the startup caps),
            // word3 = badge (0 = unbadged). init copies/mints the provider
            // endpoint (IFACES kind) into the child's CNode at dest_slot.
            // Returns the granted slot, or EINVAL when no provider exists /
            // the slot is reserved, ENOSYS when the service has no CNode.
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let kind = if words.len() > 1 { words[1] as u16 } else { 0 };
            let dest = if words.len() > 2 { words[2] } else { 0 };
            let badge = if words.len() > 3 { words[3] } else { 0 };
            if dest < 40 || dest >= (1 << CHILD_CNODE_DEPTH) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let cnode = SVC_ST[idx].cnode;
            if cnode == 0 || !SVC_ST[idx].present { out[0] = reply_err(ENOSYS_ERR); return 1; }
            let mut src = 0u64;
            for j in 0..NIFACES {
                if IFACES[j].kind == kind { src = IFACES[j].ep_slot; }
            }
            if src == 0 { out[0] = reply_err(ENOENT_ERR); return 1; }
            let rights = e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_GRANT_REPLY;
            let res = if badge != 0 {
                e::cnode_mint(dest, CHILD_CNODE_DEPTH, e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                              rights, badge, cnode)
            } else {
                e::cnode_copy(dest, CHILD_CNODE_DEPTH, e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                              rights, cnode)
            };
            if res.is_err() { out[0] = reply_err(EINVAL_ERR); return 1; }
            e::console_write(b"[init] grant_cap svc="); put_num(idx as u64);
            e::console_write(b" kind="); put_num(kind as u64);
            e::console_write(b" slot="); put_num(dest);
            e::console_write(b"\n");
            out[0] = reply_result(Ok(dest));
            1
        }
        initctl::OP_REVOKE_CAP => {
            // Dynamic capability revoke (P0-dyn): word0 = service index,
            // word1 = slot in the child's CSpace. The capability is deleted
            // from the child's CNode (seL4 CNode_Delete through the child's
            // CNode cap). Returns 0, or EINVAL when the slot is reserved or
            // the service is not running.
            let idx = arg as usize;
            if idx >= MANIFEST_N.min(MAX_SVC) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let slot = if words.len() > 1 { words[1] } else { 0 };
            if slot < 40 || slot >= (1 << CHILD_CNODE_DEPTH) { out[0] = reply_err(EINVAL_ERR); return 1; }
            let cnode = SVC_ST[idx].cnode;
            if cnode == 0 || !SVC_ST[idx].present { out[0] = reply_err(ENOSYS_ERR); return 1; }
            // CNode_Delete on the child's CNode capability (foreign CSpace):
            // invoke INV_CNODEDELETE with the child's guarded CNode cap.
            // seL4 INV_CNODEDELETE = 19 (abi_invocation.rs).
            let res = e::invoke(cnode, 19u32, &[slot, CHILD_CNODE_DEPTH], &[]);
            if res.is_err() {
                out[0] = reply_err(EINVAL_ERR); return 1;
            }
            e::console_write(b"[init] revoke_cap svc="); put_num(idx as u64);
            e::console_write(b" slot="); put_num(slot);
            e::console_write(b"\n");
            out[0] = reply_result(Ok(0));
            1
        }
        initctl::OP_IOPORT_ISSUE => {
            // seL4 X86IOPortControlIssue: the root task holds the IOPortControl
            // cap; issue an IOPort cap for [first, last] and transfer it back.
            #[cfg(target_arch = "x86_64")]
            {
                let first = words[0];
                let last = words[1];
                let dest = easy_svc::caps::alloc_slot();
                let res = e::ioport_control_issue(first, last, e::SELF_CNODE, dest, e::ROOT_DEPTH as u64);
                if res.is_err() {
                    let _ = e::cnode_delete(dest, e::ROOT_DEPTH as u64);
                    out[0] = reply_err(EINVAL_ERR);
                    out[1] = 0;
                    1
                } else {
                    out[0] = reply_result(Ok(0));
                    out[1] = dest;
                    2
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            { out[0] = reply_err(ENOSYS_ERR); 1 }
        }
        initctl::OP_EXIT => {
            let idx = arg as usize;
            let Some(di) = idx.checked_sub(MANIFEST_N.min(MAX_SVC)) else { out[0] = reply_err(EINVAL_ERR); return 1; };
            if di < MAX_DYN && DYN[di].used { DYN[di].exited = true; }
            out[0] = reply_result(Ok(0));
            1
        }
        _ => { out[0] = reply_err(ENOSYS_ERR); 1 }
    }
}

fn main() -> ! {
    unsafe {
        e::console_write(b"[init] boot: disk-only (seL4 boot model, no boot payload)\n");
        // Issue #17 / P4.16: grab the first ECAM config page before the
        // virtio scan walks the same huge device untyped (Untyped_Retype
        // allocates from free_index, so the first retype lands at the ECAM
        // base). The generic probe below finds ECAM on every arch when the
        // machine exposes it (q35 0xb000_0000, microvm 0xe000_0000, arm/riscv
        // virt 0x3f00_0000 / 0x3000_0000).
        {
            // Find the machine's PCI ECAM (q35: 0xb000_0000, microvm:
            // 0xe000_0000) and keep the first page Frame for platform. The
            // ECAM page is mapped read/write at ECAM_SCAN_VA for the scan.
            let ecam_pa = pci_find_ecam();
            ECAM_BASE_PA = ecam_pa;
            ECAM_FRAME = 0;
            scan_pci_virtio(ecam_pa);
            // platform's 4 KiB ECAM page = the page of the first found PCI
            // function (dev 0 fn 0: the host bridge) so OP_PCI_READ/ENUM keep
            // working for the microvm test (dev 0).
            if ecam_pa != 0 {
                ECAM_FRAME = dev_frame(ecam_pa);
            }
        }
        scan_virtio_devices();
        // DMA arena for the boot block device: a RAM untyped (the single
        // standard transport; the old direct 2 MiB Frame path was removed).
        let dma = match alloc_init_untyped(20) {
            Some(f) => f,
            None => { e::console_write(b"[init] no DMA untyped\n"); e::exit(1); }
        };
        if virtio_device_frame(2).is_none() {
            // No virtio-mmio block device (q35): bring up the PCI transport.
            #[cfg(target_arch = "x86_64")]
            {
                let dev = match pci_device(2) { Some(d) => &*d, None => {
                    e::console_write(b"[init] no virtio-blk device\n"); e::exit(1);
                } };
                // ECAM page for this function + its BAR page Frames.
                let ecam_page = dev.ecam;
                if ecam_page == 0 { e::console_write(b"[init] pci ecam page failed\n"); e::exit(1); }
                let mut barcaps = [0u64; 32];
                let mut nb = 0usize;
                for bi in 0..6usize {
                    for k in 0..(dev.bar_pages[bi] as usize) {
                        let f = dev.bars[bi][k];
                        if f != 0 && nb < barcaps.len() { barcaps[nb] = f; nb += 1; }
                    }
                }
                let bars = easy_virtio::init_pci_caps(ecam_page, &barcaps[..nb], dma, 2);
                if bars.bases.iter().all(|&b| b == 0) {
                    e::console_write(b"[init] pci bars not mapped\n"); e::exit(1);
                }
                if virtio_core::blk_dev::virtio_blk_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[init] virtio-pci blk init failed\n"); e::exit(1);
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            { e::console_write(b"[init] no virtio-blk device\n"); e::exit(1); }
        } else {
        let dev_frame = match virtio_device_frame(2) {
            Some(f) => f,
            None => { e::console_write(b"[init] no virtio-blk device\n"); e::exit(1); }
        };
        let base = easy_virtio::init_caps(dev_frame, dma, 2);
        if base == 0 {
            e::console_write(b"[init] virtio-blk window not found\n");
            e::exit(1);
        }
        // On DT platforms virtio-mmio devices are modern-only (version 2):
        // Page_Map must use the non-cacheable/device attribute (aarch64
        // VMAttributes Cacheable bit clear). easy_svc::caps::frame_map already
        // handles the page-table levels; here we pass device attributes so the
        // device sees our writes coherently.
        {
            let b = base as *const u32;
            let magic = core::ptr::read_volatile(b);
            let ver = core::ptr::read_volatile(b.add(1));
            let did = core::ptr::read_volatile(b.add(2));
            if magic != 0x7472_6976 || ver != 2 || did != 2 {
                e::console_write(b"[init] virtio-blk mmio probe failed\n"); e::exit(1);
            }
        }
        let irc = virtio_core::blk_dev::virtio_blk_init(easy_virtio::hal(), base as usize);
        if irc != 0 {
            e::console_write(b"[init] virtio-blk init failed\n");
            e::exit(1);
        }
        }
        let mut dev = match easy_virtio::VirtioBlk::from_inited() {
            Some(v) => v,
            None => { e::console_write(b"[init] virtio-blk unavailable\n"); e::exit(1); }
        };
        let layout = match easy_svc::store::Layout::read(&mut dev) {
            Some(l) => l,
            None => { e::console_write(b"[init] no store disk superblock\n"); e::exit(1); }
        };
        let boot = easy_svc::store::Boot::new(&layout);
        let (mut cur_gen, mut cur_slot) = match boot.current(&mut dev) {
            Some(v) => v,
            None => { e::console_write(b"[init] no active disk generation\n"); e::exit(1); }
        };
        let mframe = match alloc_init_frame(21) {
            Some(f) => f,
            None => { e::console_write(b"[init] no manifest frame\n"); e::exit(1); }
        };
        let mc = caps::alloc_slot();
        let mapped = e::cnode_copy(mc, e::ROOT_DEPTH as u64, e::SELF_CNODE, mframe, e::ROOT_DEPTH as u64,
                                   e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
            && caps::frame_map(mc, e::SELF_VSPACE, DISK_MANIFEST_VA, e::CAP_READ_WRITE, 0).is_ok();
        if !mapped { e::console_write(b"[init] manifest frame map failed\n"); e::exit(1); }
        let mbuf = core::slice::from_raw_parts_mut(DISK_MANIFEST_VA as *mut u8, 2 << 20);
        let (gen, mlen) = match boot.read_payload(&mut dev, cur_slot, mbuf) {
            Some(v) => v,
            None => { e::console_write(b"[init] disk manifest read failed\n"); e::exit(1); }
        };
        let _ = gen;
        e::console_write(b"[init] disk manifest: generation="); put_num(cur_gen);
        e::console_write(b" slot="); put_num(cur_slot as u64);
        e::console_write(b" bytes="); put_num(mlen as u64);
        e::console_write(b"\n");
        let va = DISK_MANIFEST_VA as usize;
        MANIFEST_VA = va as u64;
        let mflags = manifest::boot_flags(&mbuf[..mlen]);
        if (mflags & manifest::PFLAG_SWITCH) != 0 {
            let other = cur_slot ^ 1;
            if let Some((og, _, ok)) = boot.read_slot(&mut dev, other) {
                if ok && boot.commit(&mut dev, og, other) {
                    let (_, og2, _) = parse(va).unwrap_or((0, og, true));
                    e::console_write(b"[init] generation switch: ");
                    put_num(og2); e::console_write(b" -> "); put_num(og);
                    e::console_write(b" (slot "); put_num(other as u64); e::console_write(b")\n");
                    // Activate the staged generation's manifest itself: re-read
                    // the newly committed slot into the manifest frame and
                    // re-parse it before spawning any service.
                    if let Some((_, _nlen)) = boot.read_payload(&mut dev, other, mbuf) {
                        cur_slot = other;
                        cur_gen = og;
                    }
                }
            }
        }
        let (n, generation, _is_v3) = match parse(va) {
            Some(v) => v, None => { e::console_write(b"[init] bad manifest\n"); e::exit(1); }
        };
        MANIFEST_N = n;
        BOOT_SLOT = cur_slot;
        BOOT_GEN = cur_gen;
        e::console_write(b"[init] manifest parsed, generation=");
        put_num(generation);
        e::console_write(b" services=");
        put_num(n as u64);
        e::console_write(b" (v3)\n");
        // Resolve the dependency graph from the manifest `deps` names.
        for i in 0..n.min(MAX_SVC) { resolve_deps(i); }
        // Runtime manifest state: the active manifest is at DISK_MANIFEST_VA
        // (2 MiB frame); map a second 2 MiB frame at PREV_MANIFEST_VA for
        // OP_ROLLBACK_MANIFEST and record the active length/generation.
        ACTIVE_MANIFEST_LEN = manifest_len(DISK_MANIFEST_VA as usize);
        ACTIVE_MANIFEST_GEN = generation;
        {
            let pf = match alloc_init_frame(21) { Some(f) => f, None => { e::console_write(b"[init] prev manifest frame failed\n"); e::exit(1); } };
            let pc = caps::alloc_slot();
            if e::cnode_copy(pc, e::ROOT_DEPTH as u64, e::SELF_CNODE, pf, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
                && caps::frame_map(pc, e::SELF_VSPACE, PREV_MANIFEST_VA, e::CAP_READ_WRITE, 0).is_ok()
            {
                PREV_MANIFEST_LEN = 0;
            }
            let rf = match alloc_init_frame(21) { Some(f) => f, None => { e::console_write(b"[init] rollback tmp frame failed\n"); e::exit(1); } };
            let rc = caps::alloc_slot();
            if e::cnode_copy(rc, e::ROOT_DEPTH as u64, e::SELF_CNODE, rf, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok() {
                let _ = caps::frame_map(rc, e::SELF_VSPACE, ROLLBACK_TMP_VA, e::CAP_READ_WRITE, 0);
            }
        }

        // Permanent boot objects: the supervisor fault endpoint, the init
        // control endpoint (`IF_INIT_CTL`), their Reply objects, and per
        // service request/reply/fault caps (all outside service arenas).
        let fault_ep = match caps::create_endpoint_perm() { Ok(v) => v, Err(_) => e::exit(1) };
        // The control endpoint capability (IF_INIT_CTL) is an unbadged copy
        // of the same endpoint: faults arrive badged with service_index+1,
        // control Calls carry badge 0, so one blocking receive serves both.
        let ctl_ep = caps::alloc_slot();
        if e::cnode_mint(ctl_ep, e::ROOT_DEPTH as u64, e::SELF_CNODE, fault_ep, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0, e::SELF_CNODE).is_err() {
            e::console_write(b"[init] ctl cap mint failed\n"); e::exit(1);
        }
        let fault_reply = match caps::create_reply_perm() { Ok(v) => v, Err(_) => e::exit(1) };
        let ctl_reply = match caps::create_reply_perm() { Ok(v) => v, Err(_) => e::exit(1) };
        FAULT_EP = fault_ep; CTL_EP = ctl_ep;
        FAULT_REPLY = fault_reply; CTL_REPLY = ctl_reply;
        let mut ifaces: [IfaceEp; 32] = [IfaceEp { kind: 0, ep_slot: 0 }; 32];
        let mut nifaces = 0usize;
        ifaces[nifaces] = IfaceEp { kind: IF_INIT_CTL, ep_slot: ctl_ep };
        nifaces += 1;
        let cs = easy_svc::store::ContentStore::new(&layout);

        // Per-service permanent caps + interface endpoints.
        let mut svc_ok = [false; MAX_SVC];
        for i in 0..n.min(MAX_SVC) {
            let (svc, provides) = service(va, i);
            let ep = match caps::create_endpoint_perm() { Ok(v) => v, Err(_) => { e::console_write(b"[init] ep alloc failed\n"); e::exit(1) } };
            let rep = match caps::create_reply_perm() { Ok(v) => v, Err(_) => e::exit(1) };
            let fc = caps::alloc_slot();
            if e::cnode_mint(fc, e::ROOT_DEPTH as u64, e::SELF_CNODE, fault_ep, e::ROOT_DEPTH as u64,
                             e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, (i as u64) + 1, e::SELF_CNODE).is_err() {
                e::console_write(b"[init] fault cap mint failed\n"); e::exit(1);
            }
            SVC_ST[i].ep = ep;
            SVC_ST[i].reply = rep;
            SVC_ST[i].fault_cap = fc;
            for k in 0..32u32 {
                if provides & (1 << k) == 0 { continue; }
                if nifaces >= 32 { break; }
                ifaces[nifaces] = IfaceEp { kind: k as u16, ep_slot: ep };
                nifaces += 1;
            }
            // Load the persistent clean image frames from the disk now (init
            // owns the disk until `store` is spawned).
            svc_ok[i] = load_clean_image(&mut dev, &cs, &svc, i);
            if !svc_ok[i] {
                e::console_write(b"[init] image load failed for "); e::console_write(svc.name); e::console_write(b"\n");
            }
        }
        IFACES = ifaces;
        NIFACES = nifaces;
        // Everything allocated from here until the next reset is transient
        // per-service state reclaimed by `CNode_Revoke` on the service arena.
        INIT_SLOT_BASE = caps::next_slot();

        let mut store_idx: Option<usize> = None;
        for i in 0..n.min(MAX_SVC) {
            let (svc, _provides) = service(va, i);
            if svc.name == b"stored" { store_idx = Some(i); continue; }
            if !svc_ok[i] { continue; }
            if spawn_svc(&svc, &ifaces, nifaces, i).is_none() {
                e::console_write(b"[init] spawn failed\n");
            } else {
                e::console_write(b"[init] spawned "); e::console_write(svc.name); e::console_write(b"\n");
            }
        }
        if let Some(i) = store_idx {
            let (svc, _provides) = service(va, i);
            if svc_ok[i] {
                if spawn_svc(&svc, &ifaces, nifaces, i).is_none() {
                    e::console_write(b"[init] spawn failed\n");
                } else {
                    e::console_write(b"[init] spawned "); e::console_write(svc.name); e::console_write(b"\n");
                }
            }
        }
        e::console_write(b"[init] spawning done, nifaces="); put_num(nifaces as u64); e::console_write(b"\n");

        // seL4 MCS: init blocks in Recv while idle, so it can stay above the
        // service priorities and respond promptly to faults/control Calls
        // without spinning (a yield loop would starve itself or the services).
        let _ = e::tcb_set_priority(e::SELF_TCB, e::SELF_TCB, 240);

        // Supervisor loop: blocking receive on the shared fault/control
        // endpoint. badge == 0 is an IF_INIT_CTL Call (must be replied to);
        // badge == idx+1 is a service fault (reclaim + respawn when allowed).
        loop {
            // Configure the receive slot before each receive so transferred
            // capabilities (OP_SPAWN image/startup/blob Frame, IRQHandler)
            // are installed into RECV_SLOT (seL4 single receive slot).
            easy_svc::ipc::set_recv_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
            let (info, badge) = e::recv_with_badge(FAULT_EP, FAULT_REPLY);
            let len = e::mi_length(info) as usize;
            let mut words = [0u64; 16];
            let nw = len.min(16);
            let mut k = 0;
            while k < nw { words[k] = e::ipc_buf_get(e::IPC_W_MSG + k); k += 1; }
            // Extra caps: seL4 installs transferred caps into init's receive
            // slot. For OP_SPAWN, cap0 = image Frame, cap1 = startup Frame.
            let mut caps_in = [0u64; e::MSG_MAX_EXTRA_CAPS];
            let extra = e::mi_extra_caps(info) as usize;
            let unwrapped = e::mi_caps_unwrapped(info);
            let mut n_installed = 0usize;
            for i in 0..extra.min(e::MSG_MAX_EXTRA_CAPS) {
                if (unwrapped >> i) & 1 == 0 {
                    caps_in[n_installed] = easy_svc::ipc::RECV_SLOT;
                    n_installed += 1;
                }
                let _ = i;
            }
            if badge == 0 {
                let op = e::mi_label(info);
                let mut out = [0u64; 16];
                let nout = handle_initctl(op, &words[..nw], &mut out, &caps_in);
                // Release any capability installed into the receive slot
                // before replying (otherwise the next receive cannot install).
                if n_installed > 0 { easy_svc::session::release_recv_slot(); }
                if (op == initctl::OP_IRQ_ISSUE as u64 || op == initctl::OP_IOPORT_ISSUE as u64) && nout == 2 && out[1] != 0 {
                    let cap_slot = out[1];
                    let oinfo = e::mi_new(0, 0, 1, 1);
                    e::reply_send(FAULT_REPLY, oinfo, &out[..1], &[cap_slot]);
                    let _ = e::cnode_delete(cap_slot, e::ROOT_DEPTH as u64);
                } else {
                    let oinfo = e::mi_new(0, 0, 0, nout as u64);
                    e::reply_send(FAULT_REPLY, oinfo, &out[..nout], &[]);
                }
            } else if badge >= DYN_BADGE_BASE {
                // Dynamic child exit notification (OP_EXIT) or fault.
                let di = (badge - DYN_BADGE_BASE) as usize;
                let idx = MANIFEST_N.min(MAX_SVC) + di;
                let op = e::mi_label(info);
                if op == initctl::OP_EXIT as u64 {
                    if di < MAX_DYN && DYN[di].used { DYN[di].exited = true; }
                    let oinfo = e::mi_new(0, 0, 0, 1);
                    e::reply_send(FAULT_REPLY, oinfo, &[reply_result(Ok(0))], &[]);
                } else if di < MAX_DYN && DYN[di].used {
                    e::console_write(b"[init] dyn fault "); put_num(idx as u64); e::console_write(b"\n");
                    DYN[di].exited = true;
                    reclaim_service(idx);
                    SVC_ST[idx].present = false;
                    let oinfo = e::mi_new(0, 0, 0, 1);
                    e::reply_send(FAULT_REPLY, oinfo, &[reply_result(Ok(0))], &[]);
                } else {
                    let oinfo = e::mi_new(0, 0, 0, 1);
                    e::reply_send(FAULT_REPLY, oinfo, &[reply_result(Ok(0))], &[]);
                }
            } else {
                let idx = badge.saturating_sub(1) as usize;
                let fault_kind = e::mi_label(info);
                e::console_write(b"[init] fault "); put_num(idx as u64);
                e::console_write(b" kind="); put_num(fault_kind);
                if fault_kind == 6 {
                    e::console_write(b" ip="); put_num(words[0]);
                    e::console_write(b" addr="); put_num(words[1]);
                }
                e::console_write(b"\n");
                if idx < n.min(MAX_SVC) {
                    let (svc, _p) = service(va, idx);
                    let policy = if SVC_POLICY[idx].policy != 0xff { SVC_POLICY[idx].policy } else { svc.restart };
                    if SVC_POLICY[idx].stopped {
                        SVC_ST[idx].present = false;
                        e::console_write(b"[init] stopped (unhealthy): "); e::console_write(svc.name); e::console_write(b"\n");
                    } else if policy == RESTART_ON_FAULT || policy == RESTART_ALWAYS {
                        let _ = restart_service(idx);
                    } else {
                        SVC_ST[idx].present = false;
                        e::console_write(b"[init] no restart policy for "); e::console_write(svc.name); e::console_write(b"\n");
                    }
                }
            }
        }
    }
}

e::easy_entry!(main);

