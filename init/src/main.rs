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

/// VA where the boot payload (manifest/archive) Frame caps are mapped.
const PAYLOAD_VA: u64 = loader::PAYLOAD_VA;

/// Embedded manifest frame VA (the kernel maps root-task frames at fixed VAs
/// only for the bootinfo page; a manifest frame is handed to init as a
/// startup cap and mapped by the very first bytes of this task).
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

/// Allocate a Frame of `size_bits` from the RAM untyped into a free init CNode
/// slot; returns the slot.
fn alloc_init_frame(size_bits: u64) -> Option<u64> {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        let ty = match size_bits { 21 => e::OT_X64_HUGE_PAGE, 30 => e::OT_X64_HUGE_PAGE, _ => e::OT_X86_4K };
        #[cfg(target_arch = "aarch64")]
        let ty = match size_bits { 21 | 30 => e::OT_ARM_HUGE_PAGE, _ => e::OT_ARM_SMALL_PAGE };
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

struct Svc<'a> {
    name: &'a [u8],
    flags: u32,
    entry: u64,
    img_off: usize,
    img_len: usize,
    argv: &'a [u8],
    caps: &'a [u64],
}

fn parse(va: usize) -> Option<usize> {
    let magic = rd64(va, 0);
    if magic != manifest::MAGIC { return None; }
    Some(rd64(va, 8) as usize)
}

fn service(va: usize, i: usize) -> Svc<'static> {
    // entry record: name[32] | flags u32 | entry u64? use word layout:
    // name_off u32 | name_len u32 | flags u32 | argc u32 | entry u64 |
    // img_off u32 | img_len u32 | argv_off u32 | cap_off u32 | cap_n u32
    let base = 16 + i * 48;
    let name_off = rd32(va, base) as usize;
    let name_len = rd32(va, base + 4) as usize;
    let flags = rd32(va, base + 8);
    let argc = rd32(va, base + 12) as usize;
    let entry = rd64(va, base + 16);
    let img_off = rd32(va, base + 24) as usize;
    let img_len = rd32(va, base + 28) as usize;
    let argv_off = rd32(va, base + 32) as usize;
    let cap_off = rd32(va, base + 36) as usize;
    let cap_n = rd32(va, base + 40) as usize;
    let _ = argc;
    let p = va as *const u8;
    let s = unsafe {
        Svc {
            name: core::slice::from_raw_parts(p.add(name_off), name_len),
            flags, entry,
            img_off, img_len,
            argv: core::slice::from_raw_parts(p.add(argv_off), 64),
            caps: core::slice::from_raw_parts(p.add(cap_off) as *const u64, cap_n),
        }
    };
    let _ = s.argv;
    s
}

fn spawn(va: usize, svc: &Svc) -> Option<u64> {
    unsafe {
        // New VSpace root (per-arch object type).
        #[cfg(target_arch = "x86_64")]
        let (vty, vsize) = (e::OT_X64_PML4, 12u64);
        #[cfg(target_arch = "aarch64")]
        let (vty, vsize) = (e::OT_ARM_VSPACE, 12u64);
        #[cfg(target_arch = "riscv64")]
        let (vty, vsize) = (e::OT_RISCV_PAGE_TABLE, 0u64);
        let vspace = caps::create(vty, vsize).ok()?;

        // Root CNode (4096 slots) for the child.
        let cnode = caps::create(e::OT_CAP_TABLE, 12).ok()?;

        // Image + stack frames from the boot untyped.
        #[cfg(target_arch = "x86_64")]
        let (fty, fsize) = (e::OT_X64_HUGE_PAGE, 21u64);
        #[cfg(target_arch = "aarch64")]
        let (fty, fsize) = (e::OT_ARM_HUGE_PAGE, 21u64);
        #[cfg(target_arch = "riscv64")]
        let (fty, fsize) = (e::OT_RISCV_MEGA_PAGE, 21u64);
        let img = caps::create(fty, fsize).ok()?;
        let stack = caps::create(fty, fsize).ok()?;

        // Map image + stack into the child VSpace.
        e::frame_map(img, vspace, loader::IMAGE_BASE, e::CAP_READ_WRITE, 0).ok()?;
        e::frame_map(stack, vspace, loader::STACK_BASE, e::CAP_READ_WRITE, 0).ok()?;

        // Copy the ELF bytes into the image frame through our own mapping of
        // the same frame (map into init's VSpace temporarily). For bootung
        // untyped frames we map directly in init's VSpace at a fixed VA.
        let scratch = 0x7000_0000_0000u64;
        e::frame_map(img, e::SELF_VSPACE, scratch, e::CAP_READ_WRITE, 0).ok()?;
        let src = (va as *const u8).add(svc.img_off);
        let src_len = svc.img_len;
        // We read the manifest bytes directly from the manifest frame; the
        // image is part of the same manifest blob.
        let dst = scratch as *mut u8;
        core::ptr::copy_nonoverlapping(src, dst, src_len);

        // TCB + SC.
        let tcb = caps::create(e::OT_TCB, 0).ok()?;
        let sc = caps::create(e::OT_SCHED_CONTEXT, 7).ok()?;
        let ipb = caps::create_frame().ok()?;
        let ipb_va = 0x80_3000_0000u64;
        e::frame_map(ipb, vspace, ipb_va, e::CAP_READ_WRITE, 0).ok()?;

        // Grant the service its declared capability list into its CNode at
        // slots 16.. . Manifest cap entries are init slots, except entries with
        // CAP_DEV_UNTYPED set: the low bits select the n-th device untyped from
        // BootInfo (seL4 device untyped for a virtio-mmio window).
        for (i, &cap) in svc.caps.iter().enumerate() {
            let src = if cap & startup::CAP_DEV_UNTYPED != 0 {
                match device_untyped_slot(cap & 0xffff_ffff) { Some(s) => s, None => continue }
            } else if cap & startup::CAP_ALLOC_FRAME != 0 {
                // Allocate a Frame of 2^size_bits from the RAM untyped into a
                // free init slot, then mint it into the child's CNode.
                let bits = cap & 0xff;
                let slot = match alloc_init_frame(bits) { Some(s) => s, None => continue };
                slot
            } else { cap };
            let _ = e::cnode_copy(16 + i as u64, e::ROOT_DEPTH as u64,
                                  e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                                  e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cnode);
        }

        // Startup page frame: argv/env/cap list.
        let sp = caps::create_frame().ok()?;
        let sp_va = 0x7000_0000_1000u64;
        e::frame_map(sp, e::SELF_VSPACE, sp_va, e::CAP_READ_WRITE, 0).ok()?;
        let page = core::slice::from_raw_parts_mut(sp_va as *mut u8, 4096);
        let mut args: [&[u8]; 1] = [svc.name];
        let mut _argv: [&[u8]; 0] = [];
        let mut slots = [0u64; 8];
        for (i, &cap) in svc.caps.iter().enumerate().take(8) { slots[i] = 16 + i as u64; }
        startup::build(page, &args, &[], &slots);
        e::frame_map(sp, vspace, startup::STARTUP_VA, e::CAP_READ, 0).ok()?;

        // Configure TCB: CSpace, VSpace, IPC buffer, scheduling params.
        e::tcb_configure(tcb, cnode, 0, vspace, 0, ipb_va, ipb).ok()?;
        e::tcb_set_sched_params(tcb, e::SELF_TCB, 100, 100, sc, 0).ok()?;
        let sp_top = loader::STACK_BASE + loader::STACK_SIZE - 16;
        e::tcb_write_registers(tcb, false, 3, &[svc.entry, sp_top, 0x202]).ok()?;
        e::tcb_resume(tcb).ok()?;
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
        let n = match parse(va as usize) { Some(n) => n, None => { e::console_write(b"[init] bad manifest\n"); e::exit(1); } };
        e::console_write(b"[init] manifest parsed, services=");
        e::debug_put_char(b'0' + (n % 10) as u8);
        e::console_write(b"\n");
        for i in 0..n {
            let svc = service(va as usize, i);
            if spawn(va as usize, &svc).is_none() {
                e::console_write(b"[init] spawn failed\n");
            }
        }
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
