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
//! This is the single service-spawning implementation: zone/cube/launcher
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
use easy_svc::{caps, loader, manifest, startup};
use easy_svc::service::{CAP_OWN_EP, CAP_OWN_REPLY, CAP_IF_KIND, CAP_DEV_UNTYPED, CAP_DEV_BASE, CAP_DEV_BASE_MASK, CAP_DEV_VIRTIO, CAP_DEV_VIRTIO_ID_MASK, CAP_UNTYPED};

/// VA where the boot payload (manifest/archive) Frame caps are mapped.
const PAYLOAD_VA: u64 = loader::PAYLOAD_VA;

/// Embedded manifest frame VA (the kernel maps root-task frames at fixed VAs
/// only for the bootinfo page; a manifest frame is handed to init as a
/// startup cap and mapped by the very first bytes of this task).
/// Radix (slot-count bits) of every child service's root CNode; its CPtr depth
/// is 12 (no guard) as required by seL4 CNode_* / Untyped_Retype lookups.
const CHILD_CNODE_DEPTH: u64 = 12;
const STARTUP_CAP0: u64 = caps::STARTUP_CAP_BASE;
const STARTUP_CAP1: u64 = caps::STARTUP_CAP_BASE + 1;

static mut MANIFEST_VA: u64 = 0;

/// Slot of the n-th device untyped in BootInfo (isDevice=1), if any.
fn device_untyped_slot(n: u64) -> Option<u64> {
    unsafe {
        let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
        let cnt = end.saturating_sub(start).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64);
        let mut k = 0u64;
        for i in 0..cnt {
            let (_, _, dev) = e::bootinfo_untyped_desc(i as usize);
            if dev {
                if k == n { return Some(start + i); }
                k += 1;
            }
        }
        None
    }
}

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

/// A scanned virtio-mmio device: the virtio DeviceID and the 4 KiB Frame cap
/// retyped from the seL4 device untyped that covers its MMIO window. init
/// keeps these Frames in its own CNode and copies one to each driver that
/// declares `VirtioDevice { device_id, .. }`.
#[derive(Clone, Copy)]
struct VirtioDev { did: u8, frame: u64, window_off: u64 }
static mut VIRTIO_DEVS: [VirtioDev; 32] = [VirtioDev { did: 0, frame: 0, window_off: 0 }; 32];
static mut VIRTIO_N: usize = 0;

/// Scan the seL4 device untypeds for virtio-mmio windows: retype one 4 KiB
/// Frame per device untyped page, Page_Map it temporarily with device
/// attributes in init's VSpace, and read the virtio magic/version/deviceid
/// registers at every 0x200-aligned window offset in the page. This selects
/// devices by the virtio DeviceID (a hardware fact), not by BootInfo slot
/// order (which is not part of the seL4 ABI).
const VIRTIO_SCAN_VA: u64 = 0x7600_1000_0000;

/// Collect all virtio-mmio windows inside one huge seL4 device untyped (e.g.
/// the x86 512 MiB PCI/MMIO hole 0xe0000000..0x100000000). Untyped_Retype
/// allocates sequentially from `free_index`, so init walks through the region
/// with 2 MiB frames up to the 2 MiB chunk containing `want_base`, then
/// retypes 4 KiB frames around the declared scan base and reads the virtio
/// magic/version/DeviceID registers.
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
        if e::frame_map(frame, e::SELF_VSPACE, VIRTIO_SCAN_VA, e::CAP_READ_WRITE, 0).is_ok() {
            let w = VIRTIO_SCAN_VA as *const u32;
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
        let slot = start + i;
        let size = 1u64 << bits;
        if size <= 0x10000 {
            // Small device untyped: page-granular window scan (DT platforms).
            let pages = size / 0x1000;
            for _pg in 0..pages.min(16) {
                if VIRTIO_N >= 32 { break; }
                let frame = match caps::create_frame_from(slot) { Ok(f) => f, Err(_) => break };
                if e::frame_map(frame, e::SELF_VSPACE, VIRTIO_SCAN_VA, e::CAP_READ_WRITE, 0).is_err() {
                    let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
                    continue;
                }
                let p = VIRTIO_SCAN_VA as *const u32;
                let mut off = 0u64;
                while off < 0x1000 {
                    let w = p.add((off / 4) as usize);
                    let magic = core::ptr::read_volatile(w);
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
                    off += 0x200;
                }
                let _ = e::frame_unmap(frame);
                let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
            }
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

/// Frame cap for the virtio-mmio device with this virtio DeviceID.
unsafe fn virtio_device_frame(did: u8) -> Option<u64> {
    for i in 0..VIRTIO_N {
        if VIRTIO_DEVS[i].did == did { return Some(VIRTIO_DEVS[i].frame); }
    }
    None
}

/// Allocate a Frame of `size_bits` from the RAM untyped into a free init CNode
/// slot; returns the slot.
fn alloc_init_frame(size_bits: u64) -> Option<u64> {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        let ty = match size_bits { 21 => e::OT_X86_LARGE_PAGE, 30 => e::OT_X64_HUGE_PAGE, _ => e::OT_X86_4K };
        #[cfg(target_arch = "aarch64")]
        let ty = match size_bits { 21 => e::OT_ARM_LARGE_PAGE, 30 => e::OT_ARM_HUGE_PAGE, _ => e::OT_ARM_SMALL_PAGE };
        #[cfg(target_arch = "riscv64")]
        let ty = match size_bits { 21 | 30 => e::OT_RISCV_MEGA_PAGE, _ => e::OT_RISCV_4K_PAGE };
        let ut = ram_untyped_slot()?;
        let slot = caps::alloc_slot();
        e::untyped_retype(ut, ty, size_bits, e::SELF_CNODE, 0, 0, slot, 1).ok()?;
        Some(slot)
    }
}

/// Boot RAM untyped slot (largest non-device untyped) for allocating objects.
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
    flags: u32,
    entry: u64,
    img_off: usize,
    img_len: usize,
    argv: &'a [u8],
    argv_len: usize,
    env: &'a [u8],
    env_len: usize,
    caps: &'a [u64],
    sc_budget: u64,
    sc_period: u64,
    priority: u8,
    restart: u8,
    image_hash: u64,
}

/// Parse the manifest header. Returns (service_count, generation, is_v2).
fn parse(va: usize) -> Option<(usize, u64, bool)> {
    let magic = rd64(va, 0);
    if magic == manifest::MAGIC {
        Some((rd64(va, 8) as usize, rd64(va, 16), true))
    } else if magic == manifest::MAGIC_V1 {
        Some((rd64(va, 8) as usize, 0, false))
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

fn service(va: usize, i: usize, v2: bool) -> (Svc<'static>, u32) {
    let (base, rb) = if v2 { (manifest::HEADER_BYTES + i * manifest::RECORD_BYTES, manifest::RECORD_BYTES) }
                     else { (16 + i * manifest::RECORD_BYTES_V1, manifest::RECORD_BYTES_V1) };
    let _ = rb;
    let name_off = rd32(va, base) as usize;
    let name_len = rd32(va, base + 4) as usize;
    let flags = rd32(va, base + 8);
    let _argc = rd32(va, base + 12) as usize;
    let entry = rd64(va, base + 16);
    let img_off = rd32(va, base + 24) as usize;
    let img_len = rd32(va, base + 28) as usize;
    let argv_off = rd32(va, base + 32) as usize;
    let cap_off = rd32(va, base + 36) as usize;
    let cap_n = rd32(va, base + 40) as usize;
    let provides = rd32(va, base + 44);
    let p = va as *const u8;
    let s = unsafe {
        if v2 {
            let ver_off = rd32(va, base + 48) as usize;
            let ver_len = rd32(va, base + 52) as usize;
            let deps_off = rd32(va, base + 56) as usize;
            let deps_len = rd32(va, base + 60) as usize;
            let _ver = core::slice::from_raw_parts(p.add(ver_off), ver_len);
            let _deps = core::slice::from_raw_parts(p.add(deps_off), deps_len);
            let env_off = rd32(va, base + 96) as usize;
            let env_len = rd32(va, base + 100) as usize;
            // argv and env are laid out consecutively in build_v2 (argv then env)
            let argv_len = if env_off > argv_off { env_off - argv_off } else { 0 };
            Svc {
                name: core::slice::from_raw_parts(p.add(name_off), name_len),
                flags, entry,
                img_off, img_len,
                argv: core::slice::from_raw_parts(p.add(argv_off), argv_len),
                argv_len,
                env: core::slice::from_raw_parts(p.add(env_off), env_len),
                env_len,
                caps: core::slice::from_raw_parts(p.add(cap_off) as *const u64, cap_n),
                sc_budget: rd64(va, base + 64),
                sc_period: rd64(va, base + 72),
                priority: rd32(va, base + 80) as u8,
                restart: rd32(va, base + 84) as u8,
                image_hash: rd64(va, base + 88),
            }
        } else {
            Svc {
                name: core::slice::from_raw_parts(p.add(name_off), name_len),
                flags, entry,
                img_off, img_len,
                argv: core::slice::from_raw_parts(p.add(argv_off), 64),
                argv_len: 64,
                env: &[],
                env_len: 0,
                caps: core::slice::from_raw_parts(p.add(cap_off) as *const u64, cap_n),
                sc_budget: 0, sc_period: 0, priority: 0, restart: 1, image_hash: 0,
            }
        }
    };
    (s, provides)
}

/// Boot disk image carried in the boot payload (manifest header flags/offset).
fn payload_disk() -> Option<(u32, usize)> {
    let va = unsafe { MANIFEST_VA } as usize;
    if va == 0 { return None; }
    let flags = rd32(va, 24);
    if flags & manifest::PFLAG_DISK == 0 { return None; }
    let off = rd32(va, 28);
    let (_, _, size) = unsafe { e::boot_payload()? };
    if off == 0 || (off as u64) + 4096 > size { return None; }
    Some((off, size.saturating_sub(off as u64) as usize))
}

/// Copy a boot-disk chunk [off, off+len) into `dst` (a Frame mapped in init's
/// VSpace). Returns bytes copied (word-aligned by the caller).
unsafe fn copy_disk_into(dst: *mut u8, off: usize, len: usize) -> bool {
    let (disk_off, _sz) = match payload_disk() { Some(v) => v, None => return false };
    let va = MANIFEST_VA as usize;
    let src = (va + disk_off as usize + off) as *const u8;
    // src was mapped read-only by the kernel frame cap; copy word-wise.
    let mut i = 0usize;
    while i + 8 <= len {
        let w = core::ptr::read_volatile(src.add(i) as *const u64);
        core::ptr::write_volatile(dst.add(i) as *mut u64, w);
        i += 8;
    }
    while i < len { core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i))); i += 1; }
    true
}

const STORE_BUF_VA: u64 = 0x7500_0000_0000;
/// Per-service BootInfo page VA (read-only in the child VSpace).
const CHILD_BOOTINFO_VA: u64 = 0x87_0000_0000;
/// VA in init where the manifest read from the store service is mapped.
const STORE_MANIFEST_VA: u64 = 0x7500_2000_0000;

/// Map a frame cap into init's VSpace at a scratch VA, run `f` with the VA,
/// then unmap the copy (the original cap stays for the child).
unsafe fn with_frame_map(cap: u64, va: u64, write: bool, f: impl FnOnce(u64)) -> bool {
    let copy = caps::alloc_slot();
    let rights = if write { e::CAP_READ | e::CAP_WRITE } else { e::CAP_READ };
    if e::cnode_copy(copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, cap, e::ROOT_DEPTH as u64,
                     rights, e::SELF_CNODE).is_err() { return false; }
    let map_rights = if write { e::CAP_READ_WRITE } else { e::CAP_READ };
    if e::frame_map(copy, e::SELF_VSPACE, va, map_rights, 0).is_err() {
        let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
        return false;
    }
    f(va);
    let _ = e::frame_unmap(copy);
    let _ = e::cnode_delete(copy, e::ROOT_DEPTH as u64);
    true
}

/// Copy the boot disk into a freshly allocated Frame of `size_bits` and return
/// the frame cap slot (granted to the store service as BootDisk).
unsafe fn make_boot_disk_frame(size_bits: u64) -> Option<u64> {
    let (_, sz) = payload_disk()?;
    let frame = alloc_init_frame(size_bits)?;
    let total = (1usize << size_bits).min(sz.max(4096));
    let ok = with_frame_map(frame, STORE_BUF_VA, true, |va| {
        copy_disk_into(va as *mut u8, 0, total);
    });
    if !ok { return None; }
    Some(frame)
}

/// Copy an ELF64 image's PT_LOAD segments into a frame mapped at
/// `loader::IMAGE_BASE` (vaddr - IMAGE_BASE). Returns false on a malformed ELF.
fn load_elf_segments(img: *const u8, len: usize, dst: *mut u8) -> bool {
    unsafe {
        if len < 64 || core::slice::from_raw_parts(img, 4) != b"\x7fELF" { return false; }
        let g16 = |o: usize| u16::from_le_bytes([core::ptr::read_volatile(img.add(o)), core::ptr::read_volatile(img.add(o + 1))]) as usize;
        let g32 = |o: usize| u32::from_le_bytes([core::ptr::read_volatile(img.add(o)), core::ptr::read_volatile(img.add(o + 1)), core::ptr::read_volatile(img.add(o + 2)), core::ptr::read_volatile(img.add(o + 3))]) as usize;
        let g64 = |o: usize| -> u64 {
            let mut b = [0u8; 8];
            for i in 0..8 { b[i] = core::ptr::read_volatile(img.add(o + i)); }
            u64::from_le_bytes(b)
        };
        let phoff = g64(0x20) as usize;
        let phentsize = g16(0x36);
        let phnum = g16(0x38);
        if phoff == 0 || phentsize < 56 { return false; }
        let mut loaded = 0usize;
        for i in 0..phnum {
            let ph = phoff + i * phentsize;
            if ph + 56 > len { return false; }
            if g32(ph) != 1 { continue; } // PT_LOAD
            let off = g64(ph + 8) as usize;
            let vaddr = g64(ph + 16);
            let filesz = g64(ph + 32) as usize;
            let memsz = g64(ph + 40) as usize;
            if memsz < filesz || off + filesz > len { return false; }
            let rel = match vaddr.checked_sub(loader::IMAGE_BASE) {
                Some(r) if (r as usize) + memsz <= loader::IMAGE_SIZE as usize => r as usize,
                _ => return false,
            };
            if filesz > 0 {
                core::ptr::copy_nonoverlapping(img.add(off), dst.add(rel), filesz);
            }
            loaded += 1;
        }
        loaded > 0
    }
}

fn fail_at(tag: u8) -> Option<u64> {
    e::console_write(b"[init] spawn fail@");
    e::console_put(tag);
    e::console_write(b"\n");
    None
}

fn spawn(va: usize, svc: &Svc, ifaces: &[IfaceEp; 32], nifaces: usize, provides: u32, init_eps: &mut [IfaceEp; 32], init_ep_n: &mut usize) -> Option<u64> {
    unsafe {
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

        // Root CNode (4096 slots) for the child. seL4's root CNode cap carries
        // the guard that makes 64-bit CPtrs resolve directly into the table
        // (guard_size = 64 - radix, guard = 0, see `create_root_cnode`). The
        // same guard must be on the cap installed at the child's
        // InitThreadCNode slot so receiveCNode=SELF_CNODE resolves with
        // depth 64 (seL4 CNode lookup is guard-aware).
        let cnode = match caps::create(e::OT_CAP_TABLE, 12) { Ok(v) => v, Err(_) => return fail_at(b'2') };
        // Guarded view of the same CNode (seL4 root CNode caps carry
        // guardSize = wordBits - sizeBits so 64-bit CPtrs resolve directly).
        // Installed at the child's InitThreadCNode slot so receiveCNode =
        // SELF_CNODE resolves with depth 64 (seL4 CNode lookup is guard-aware).
        let cnode_guarded = caps::alloc_slot();
        // CNode mint: capData = (guard << 6) | guard_size; guard_size = 52,
        // guard = 0 (the seL4 root-CNode guard encoding).
        let guard_data = (64u64 - CHILD_CNODE_DEPTH) & 0x3f;
        if e::cnode_mint(cnode_guarded, e::ROOT_DEPTH as u64, e::SELF_CNODE,
                         cnode, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT,
                         guard_data, e::SELF_CNODE).is_err() { return fail_at(b'2'); }

        // Image + stack frames from the boot untyped.
        // 2 MiB large page frames (size bits 21); the 1 GiB types are bits 30.
        #[cfg(target_arch = "x86_64")]
        let (fty, fsize) = (e::OT_X86_LARGE_PAGE, 21u64);
        #[cfg(target_arch = "aarch64")]
        let (fty, fsize) = (e::OT_ARM_LARGE_PAGE, 21u64);
        #[cfg(target_arch = "riscv64")]
        let (fty, fsize) = (e::OT_RISCV_MEGA_PAGE, 21u64);
        let img = match caps::create(fty, fsize) { Ok(v) => v, Err(_) => return fail_at(b'3') };
        let stack = match caps::create(fty, fsize) { Ok(v) => v, Err(_) => return fail_at(b'4') };

        // Map image + stack into the child VSpace.
        if e::frame_map(img, vspace, loader::IMAGE_BASE, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'5'); }
        if e::frame_map(stack, vspace, loader::STACK_BASE, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'6'); }

        // Copy the ELF bytes into the image frame through our own mapping of
        // the same frame (map into init's VSpace temporarily). For bootung
        // untyped frames we map directly in init's VSpace at a fixed VA.
        // seL4: a Frame cap maps at exactly one VA; copy the cap to map the
        // same frame into init's own VSpace for the ELF copy.
        // Scratch VA in init's own VSpace for copying the ELF into the frame:
        // must not overlap the 2 MiB huge mapping at 0x7000_0000_0000 nor the
        // startup-page scratch at 0x7000_0000_1000.
        let scratch = 0x7600_0000_0000u64;
        let img_copy = caps::alloc_slot();
        if e::cnode_copy(img_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, img, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'j'); }
        match e::frame_map(img_copy, e::SELF_VSPACE, scratch, e::CAP_READ_WRITE, 0) {
            Ok(()) => {}
            Err(er) => { e::console_write(b"[init] img map err "); put_num(er as u64); e::console_write(b"\n"); return fail_at(b'k'); }
        }
        let src = (va as *const u8).add(svc.img_off);
        let src_len = svc.img_len;
        // The image is part of the same manifest blob mapped at PAYLOAD_VA.
        // Load PT_LOAD segments at their virtual addresses (file offsets do not
        // generally equal vaddr - IMAGE_BASE); zero the frame first.
        let dst = scratch as *mut u8;
        core::ptr::write_bytes(dst, 0, loader::IMAGE_SIZE as usize);
        if !load_elf_segments(src, src_len, dst as *mut u8) {
            return fail_at(b'k');
        }
        // Unmap the scratch copy so the next service can reuse the VA.
        let _ = e::frame_unmap(img_copy);

        // TCB + SC.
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
        //   slot 15 = RAM untyped cap carved from init's boot untyped; its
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
        // A service that declares `CapDecl::Untyped(bits)` gets a RAM untyped
        // carved from init's boot untyped; its slot is recorded here and
        // published in the child's BootInfo `untyped` range below.
        let mut child_ut_slot: u64 = 0;
        let mut child_ut_bits: u64 = 0;
        let ipb_va = 0x80_3000_0000u64;
        if e::frame_map(ipb, vspace, ipb_va, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'B'); }

        // Grant the service its declared capability list into its CNode at
        // slots 16.. . Manifest cap entries are init slots, except entries with
        // CAP_DEV_UNTYPED set: the low bits select the n-th device untyped from
        // BootInfo (seL4 device untyped for a virtio-mmio window).
        // For each provided interface, create the service's request endpoint
        // in init's CNode and publish it, so services started later (or the
        // same service's own endpoint) can reference it by interface kind.
        let mut own_ep: u64 = 0;
        for k in 0..32u32 {
            if provides & (1 << k) == 0 { continue; }
            if let Ok(ep) = caps::create_endpoint() {
                if *init_ep_n < 32 {
                    init_eps[*init_ep_n] = IfaceEp { kind: k as u16, ep_slot: ep };
                    *init_ep_n += 1;
                }
                if own_ep == 0 { own_ep = ep; }
            }
        }
        for (i, &cap) in svc.caps.iter().enumerate() {
            let src = if cap & CAP_OWN_EP != 0 {
                if own_ep == 0 { own_ep = caps::create_endpoint().ok()?; }
                own_ep
            } else if cap & CAP_OWN_REPLY != 0 {
                caps::create_reply().ok()?
            } else if cap & CAP_IF_KIND != 0 {
                let kind = (cap & 0xffff) as u16;
                let mut found = 0u64;
                for j in 0..nifaces { if ifaces[j].kind == kind { found = ifaces[j].ep_slot; } }
                if found == 0 { continue; }
                found
            } else if cap & CAP_DEV_VIRTIO != 0 {
                let did = ((cap >> 48) & CAP_DEV_VIRTIO_ID_MASK) as u8;
                match virtio_device_frame(did) { Some(s) => s, None => {
                    e::console_write(b"[init] no virtio device "); put_num(did as u64); e::console_write(b" for "); e::console_write(svc.name); e::console_write(b"\n");
                    continue;
                } }
            } else if cap & CAP_DEV_BASE != 0 {
                match device_untyped_slot_at(cap & CAP_DEV_BASE_MASK) { Some(s) => s, None => continue }
            } else if cap & CAP_DEV_UNTYPED != 0 {
                match device_untyped_slot(cap & 0xffff_ffff) { Some(s) => s, None => continue }
            } else if cap & startup::CAP_ALLOC_FRAME != 0 {
                let bits = cap & 0xff;
                match alloc_init_frame(bits) { Some(s) => s, None => continue }
            } else if cap & startup::CAP_BOOT_DISK != 0 {
                let bits = cap & 0xff;
                match make_boot_disk_frame(bits) { Some(s) => s, None => alloc_init_frame(bits)? }
            } else if cap & CAP_UNTYPED != 0 {
                let bits = cap & 0xff;
                let ut = ram_untyped_slot()?;
                let uslot = caps::alloc_slot();
                if e::untyped_retype(ut, e::OT_UNTYPED, bits,
                                     e::SELF_CNODE, 0, 0, uslot, 1).is_err() {
                    e::console_write(b"[init] untyped retype failed for "); e::console_write(svc.name); e::console_write(b"\n");
                    continue;
                }
                if child_ut_slot == 0 { child_ut_slot = 16 + i as u64; child_ut_bits = bits; }
                uslot
            } else { cap };
            // The child CNode has radix 12 and no guard: seL4 depth = 12.
            // The child CNode has radix 12 and no guard: seL4 depth = 12.
            let _ = e::cnode_copy(16 + i as u64, CHILD_CNODE_DEPTH,
                                  e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                                  e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        }

        // Startup page frame: argv/env/cap list. argv[0] is always the service
        // name; argv[1..] come from the manifest, followed by NUL-separated env.
        let sp = match caps::create_frame() { Ok(v) => v, Err(_) => return fail_at(b'C') };
        let sp_va = 0x7400_0000_1000u64;
        // seL4: one Frame cap maps at one place; map a copy into init's own
        // VSpace for writing the startup page, keep the original for the child.
        let sp_copy = caps::alloc_slot();
        if e::cnode_copy(sp_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, sp, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'D'); }
        if e::frame_map(sp_copy, e::SELF_VSPACE, sp_va, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'D'); }
        let page = core::slice::from_raw_parts_mut(sp_va as *mut u8, 4096);
        let mut args: [&[u8]; 33] = [&[]; 33];
        args[0] = svc.name;
        let mut nargs = 1usize;
        let mut p = 0usize;
        while p < svc.argv_len && nargs < 33 {
            let st = p;
            while p < svc.argv_len && svc.argv[p] != 0 { p += 1; }
            if p > st { args[nargs] = &svc.argv[st..p]; nargs += 1; }
            p += 1;
        }
        let mut envs: [&[u8]; 32] = [&[]; 32];
        let mut nenv = 0usize;
        let mut q = 0usize;
        while q < svc.env_len && nenv < 32 {
            let st = q;
            while q < svc.env_len && svc.env[q] != 0 { q += 1; }
            if q > st { envs[nenv] = &svc.env[st..q]; nenv += 1; }
            q += 1;
        }
        let mut slots = [0u64; 8];
        for (i, &cap) in svc.caps.iter().enumerate().take(8) { slots[i] = 16 + i as u64; }
        startup::build(page, &args[..nargs], &envs[..nenv], &slots);
        let _ = e::frame_unmap(sp_copy);
        match e::frame_map(sp, vspace, startup::STARTUP_VA, e::CAP_READ, 0) {
            Ok(()) => {}
            Err(er) => {
                e::console_write(b"[init] sp map err "); put_num(er as u64);
                e::console_write(b" sp="); put_num(sp);
                e::console_write(b" tag="); put_num(e::debug_cap_identify(sp));
                e::console_write(b" vs="); put_num(vspace);
                e::console_write(b" vstag="); put_num(e::debug_cap_identify(vspace));
                e::console_write(b"\n");
                return fail_at(b'E');
            }
        }

        // seL4 child BootInfo page (read-only): at minimum BI_IPC_BUFFER so
        // the service runtime (easyrt) binds its IPC buffer. The page is
        // mapped at CHILD_BOOTINFO_VA and its VA is passed in rdi.
        let bi_frame = match caps::create_frame() { Ok(v) => v, Err(_) => return fail_at(b'J') };
        let bi_copy = caps::alloc_slot();
        if e::cnode_copy(bi_copy, e::ROOT_DEPTH as u64, e::SELF_CNODE, bi_frame, e::ROOT_DEPTH as u64,
                         e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_err() { return fail_at(b'K'); }
        if e::frame_map(bi_copy, e::SELF_VSPACE, STORE_BUF_VA + 0x1000, e::CAP_READ_WRITE, 0).is_err() { return fail_at(b'L'); }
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
                // One RAM untyped descriptor (slot order matches the range).
                // paddr is informational for easy-svc (the cap carries the object).
                put(e::BI_UNTYPED_LIST, 0);
                put(e::BI_UNTYPED_LIST + 1, child_ut_bits);
            } else {
                put(e::BI_UNTYPED, 0);
                put(e::BI_UNTYPED + 1, 0);
            }
        }
        let _ = e::frame_unmap(bi_copy);
        let _ = e::cnode_delete(bi_copy, e::ROOT_DEPTH as u64);
        if e::frame_map(bi_frame, vspace, CHILD_BOOTINFO_VA, e::CAP_READ, 0).is_err() { return fail_at(b'M'); }

        // Configure TCB: CSpace, VSpace, IPC buffer, scheduling params. The
        // CSpace data encodes the root CNode guard: guard_size = 64 - radix
        // (12) = 52, guard = 0, so full 64-bit CPtrs resolve directly to slots.
        if e::tcb_configure(tcb, cnode_guarded, 0, vspace, 0, ipb_va, ipb).is_err() { return fail_at(b'F'); }
        // Declared scheduler resources (0 = init defaults 100/100/prio 100).
        let budget = if svc.sc_budget == 0 { 100 } else { svc.sc_budget };
        let period = if svc.sc_period == 0 { 100 } else { svc.sc_period };
        let prio = if svc.priority == 0 { 100 } else { svc.priority as u64 };
        // Always configure the SC (default 100/100) so services without an
        // explicit manifest resource declaration still get a schedulable SC.
        let _ = caps::configure_sc(sc, budget, period);
        if e::tcb_set_sched_params(tcb, e::SELF_TCB, prio, prio, sc, 0).is_err() { return fail_at(b'G'); }
        let sp_top = loader::STACK_BASE + loader::STACK_SIZE - 16;
        // Register frame order (x86 ctx_set): 0=FaultIP(entry), 1=RSP, 2=FLAGS,
        // ... 8=RDI (bootinfo pointer). Write 9 registers so rdi is set.
        if e::tcb_write_registers(tcb, false, 9,
            &[svc.entry, sp_top, 0x202, 0, 0, 0, 0, 0, CHILD_BOOTINFO_VA]).is_err() { return fail_at(b'H'); }
        if e::tcb_resume(tcb).is_err() { return fail_at(b'I'); }
        Some(tcb)
    }
}

fn main() -> ! {
    unsafe {
        // Manifest: the kernel grants the boot payload (manifest/archive) as
        // one Frame cap per page via BootInfo (BI_BOOT_PAYLOAD_SLOT/PAGES/SIZE).
        // Map each page read-only at PAYLOAD_VA and parse the manifest there.
        let mut va = 0u64;
        if let Some((slot, pages, _size)) = e::boot_payload() {
            for i in 0..pages.min(512) {
                let at = PAYLOAD_VA + i * 0x1000;
                if e::frame_map(slot + i, e::SELF_VSPACE, at, e::CAP_READ, 0).is_ok() {
                    if i == 0 { va = PAYLOAD_VA; }
                } else {
                    break;
                }
            }
        }
        if va == 0 {
            // Legacy fallback: manifest Frame cap granted at slot 16.
            let mcap = STARTUP_CAP0;
            if e::debug_cap_identify(mcap) != 0 {
                let at = PAYLOAD_VA;
                if e::frame_map(mcap, e::SELF_VSPACE, at, e::CAP_READ, 0).is_ok() { va = at; }
            }
        }
        if va == 0 {
            e::console_write(b"[init] no manifest payload; idle\n");
            loop { e::yield_now(); }
        }
        MANIFEST_VA = va;
        let (n, generation, v2) = match parse(va as usize) {
            Some(v) => v, None => { e::console_write(b"[init] bad manifest\n"); e::exit(1); }
        };
        e::console_write(b"[init] manifest parsed, generation=");
        put_num(generation);
        e::console_write(b" services=");
        put_num(n as u64);
        e::console_write(if v2 { b" (v2)\n" } else { b" (v1)\n" });
        let mut ifaces: [IfaceEp; 32] = [IfaceEp { kind: 0, ep_slot: 0 }; 32];
        let mut nifaces = 0usize;
        // A boot disk payload (manifest header PFLAG_DISK) is turned into a
        // Frame for the `store` service, which owns the three-region disk
        // (boot A/B generations, content-addressed store, data).
        let disk_manifest = manifest::payload_flags(&core::slice::from_raw_parts(va as *const u8, 32));
        scan_virtio_devices();
        let mut store_spawned = false;
        for i in 0..n {
            let (svc, provides) = service(va as usize, i, v2);
            let snap = ifaces;
            let nsnap = nifaces;
            let mut new_eps: [IfaceEp; 32] = [IfaceEp { kind: 0, ep_slot: 0 }; 32];
            let mut new_n = 0usize;
            if spawn(va as usize, &svc, &snap, nsnap, provides, &mut new_eps, &mut new_n).is_none() {
                e::console_write(b"[init] spawn failed\n");
            } else {
                e::console_write(b"[init] spawned "); e::console_write(svc.name); e::console_write(b"\n");
                if svc.name == b"store" { store_spawned = true; }
                for k in 0..new_n {
                    if nifaces < 32 { ifaces[nifaces] = new_eps[k]; nifaces += 1; }
                }
            }
        }
        // ---- generation boot: read the active manifest from the store ----
        if store_spawned && (disk_manifest & manifest::PFLAG_DISK) != 0 {
            let mut store_ep = 0u64;
            for k in 0..nifaces { if ifaces[k].kind == easy_svc::proto::IF_STORE { store_ep = ifaces[k].ep_slot; } }
            if store_ep != 0 {
                let client = easy_svc::store::client::StoreClient::new(store_ep);
                // Optional A/B switch: activate the staged (other) slot.
                if (disk_manifest & manifest::PFLAG_SWITCH) != 0 {
                    match client.current() {
                      Err(_) => {}
                      Ok((cur_gen, cur_slot, _, ok)) => {
                        let other = cur_slot ^ 1;
                        if ok {
                          if let Ok(next_gen) = client.slot_generation(other) {
                            match client.switch(next_gen, other) {
                                Ok(()) => {
                                    e::console_write(b"[init] generation switch: ");
                                    put_num(cur_gen); e::console_write(b" -> "); put_num(next_gen);
                                    e::console_write(b" (slot "); put_num(other as u64); e::console_write(b")\n");
                                }
                                Err(_) => e::console_write(b"[init] generation switch failed\n"),
                            }
                          }
                        }
                      }
                    }
                }
                // Read the active generation's manifest into a 2 MiB frame.
                #[cfg(target_arch = "x86_64")]
                let disk_bits = 21u64;
                #[cfg(target_arch = "aarch64")]
                let disk_bits = 21u64;
                #[cfg(target_arch = "riscv64")]
                let disk_bits = 21u64;
                if let Some(mframe) = alloc_init_frame(disk_bits) {
                    let mc = caps::alloc_slot();
                    let ok = e::cnode_copy(mc, e::ROOT_DEPTH as u64, e::SELF_CNODE, mframe, e::ROOT_DEPTH as u64,
                                           e::CAP_READ | e::CAP_WRITE, e::SELF_CNODE).is_ok()
                        && e::frame_map(mc, e::SELF_VSPACE, STORE_MANIFEST_VA, e::CAP_READ_WRITE, 0).is_ok();
                    if ok {
                        let buf = core::slice::from_raw_parts_mut(STORE_MANIFEST_VA as *mut u8, 2 << 20);
                        match client.read_current(buf) {
                            Ok((gen, len)) => {
                                e::console_write(b"[init] active generation "); put_num(gen);
                                e::console_write(b" manifest "); put_num(len as u64);
                                e::console_write(b" bytes from store\n");
                                if let Some((sn, sgen, sv2)) = parse(STORE_MANIFEST_VA as usize) {
                                    e::console_write(b"[init] store manifest parsed, generation=");
                                    put_num(sgen); e::console_write(b" services="); put_num(sn as u64);
                                    e::console_write(if sv2 { b" (v2)\n" } else { b" (v1)\n" });
                                    for i in 0..sn {
                                        let (svc, provides) = service(STORE_MANIFEST_VA as usize, i, sv2);
                                        if svc.name == b"store" { continue; }
                                        let snap = ifaces;
                                        let nsnap = nifaces;
                                        let mut new_eps: [IfaceEp; 32] = [IfaceEp { kind: 0, ep_slot: 0 }; 32];
                                        let mut new_n = 0usize;
                                        if spawn(STORE_MANIFEST_VA as usize, &svc, &snap, nsnap, provides, &mut new_eps, &mut new_n).is_none() {
                                            e::console_write(b"[init] gen spawn failed\n");
                                        } else {
                                            e::console_write(b"[init] spawned "); e::console_write(svc.name); e::console_write(b"\n");
                                            for k in 0..new_n {
                                                if nifaces < 32 { ifaces[nifaces] = new_eps[k]; nifaces += 1; }
                                            }
                                        }
                                    }
                                } else {
                                    e::console_write(b"[init] bad store manifest; keeping boot manifest\n");
                                }
                            }
                            Err(_) => { e::console_write(b"[init] store manifest read failed\n"); }
                        }
                    }
                }
            }
        }
        e::console_write(b"[init] spawning done, nifaces="); put_num(nifaces as u64); e::console_write(b"\n");
        // Supervise: yield forever (fault supervision handled by init's
        // fault endpoints in full deployments).
        loop { e::yield_now(); }
    }
}


e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
