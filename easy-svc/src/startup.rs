//! Startup parameters for services.
//!
//! A child service cannot receive `argc/argv` in registers (the seL4 initial
//! register state is only PC/SP/bootinfo). The shared convention across
//! init, zone, unixulator, darwulator and andrulator is a read-only
//! **startup page** mapped at `STARTUP_VA` containing argc/argv/env and the
//! list of interface capability slots granted by the parent:
//!
//! ```text
//! offset 0:  magic  = "EASYSVC1"
//! offset 8:  argc
//! offset 16: env_count
//! offset 24: cap_count
//! offset 32: argc * (u32 off, u32 len)
//! offset ...: env_count * (u32 off, u32 len)
//! offset ...: cap_count * (u64 slot)
//! offset 1024: string blob (argv then env)
//! ```
//!
//! The page is a Frame mapped into the child's VSpace at [`STARTUP_VA`] by the
//! parent (using `Page_Map`) before `TCB_Resume`.


#[cfg(target_arch = "riscv64")]
pub const STARTUP_VA: u64 = 0x2C_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const STARTUP_VA: u64 = 0x86_0000_0000;
pub const STARTUP_MAGIC: u64 = u64::from_le_bytes(*b"EASYSVC1");
pub const BLOB_OFF: usize = 1024;
pub const MAX_ARGS: usize = 64;
/// Maximum number of startup capability slots advertised in the startup page.
/// init grants every declared requirement (including all RAM untyped caps and
/// interface endpoints) and lists each one's actual CNode slot here; services
/// with more than a handful of caps (e.g. linuxserver with two untypeds plus
/// its interface endpoints) must be able to discover all of them.
pub const MAX_CAPS: usize = 64;
// Cap entry encoding flags live in `crate::service` (single source of truth).
pub use crate::service::{CAP_DEV_UNTYPED, CAP_DEV_BASE, CAP_DEV_VIRTIO, CAP_ALLOC_FRAME, CAP_UNTYPED};

#[inline]
unsafe fn r64(base: *const u8, off: usize) -> u64 {
    core::ptr::read_volatile(base.add(off) as *const u64)
}

/// Read the startup page at `STARTUP_VA`; returns `(argc, envc, cap_count)` or
/// `None` when the page is absent/not a startup page.
pub fn header() -> Option<(usize, usize, usize)> {
    unsafe {
        let p = STARTUP_VA as *const u8;
        if r64(p, 0) != STARTUP_MAGIC { return None; }
        Some((r64(p, 8) as usize, r64(p, 16) as usize, r64(p, 24) as usize))
    }
}

/// Copy the i-th argument into `dst`; returns its length (0 when absent).
pub fn argv(i: usize, dst: &mut [u8]) -> usize { entry(0, i, dst) }
/// Copy the i-th environment string into `dst`; returns its length.
pub fn env(i: usize, dst: &mut [u8]) -> usize {
    let argc = match header() { Some((a, _, _)) => a, None => return 0 };
    entry(argc, i, dst)
}
/// Slot of the i-th granted interface capability from the startup page.
pub fn cap_slot(i: usize) -> Option<u64> {
    let (argc, envc, ncaps) = header()?;
    if i >= ncaps { return None; }
    let off = 32 + (argc + envc) * 8 + i * 8;
    Some(unsafe { r64(STARTUP_VA as *const u8, off) })
}

fn entry(base_index: usize, i: usize, dst: &mut [u8]) -> usize {
    let argc = match header() { Some((a, _, _)) => a, None => return 0 };
    let (_, envc, _) = header().unwrap();
    let count = if base_index == 0 { argc } else { envc };
    if i >= count { return 0; }
    let off = 32 + (base_index + i) * 8;
    let p = STARTUP_VA as *const u8;
    // Each entry is [u32 offset][u32 length] (build() writes two u32s).
    let o = unsafe { r32(p, off) } as usize;
    let l = unsafe { r32(p, off + 4) } as usize;
    let n = l.min(dst.len());
    unsafe { core::ptr::copy_nonoverlapping(p.add(o), dst.as_mut_ptr(), n) };
    n
}

#[inline]
unsafe fn r32(base: *const u8, off: usize) -> u32 {
    core::ptr::read_volatile(base.add(off) as *const u32)
}

/// Write the startup page into `dst` (a mapped 4 KiB frame). Returns false if
/// the data does not fit. `cap_slots` are written as the granted slot list.
pub fn build(dst: &mut [u8], argv: &[&[u8]], env: &[&[u8]], cap_slots: &[u64]) -> bool {
    if dst.len() < 4096 || argv.len() > MAX_ARGS || env.len() > MAX_ARGS { return false; }
    if cap_slots.len() > MAX_CAPS { return false; }
    let mut off = BLOB_OFF;
    let mut entries = [0u32; (MAX_ARGS * 2) * 2];
    let mut nent = 0usize;
    for (kind, list) in [(0usize, argv), (1usize, env)] {
        for s in list {
            if nent >= MAX_ARGS * 2 { return false; }
            if off + s.len() > dst.len() { return false; }
            dst[off..off + s.len()].copy_from_slice(s);
            entries[nent * 2] = off as u32;
            entries[nent * 2 + 1] = s.len() as u32;
            nent += 1;
            off += s.len();
            let _ = kind;
        }
    }
    for b in &mut dst[..32] { *b = 0; }
    put64(dst, 0, STARTUP_MAGIC);
    put64(dst, 8, argv.len() as u64);
    put64(dst, 16, env.len() as u64);
    put64(dst, 24, cap_slots.len() as u64);
    let mut e = 0usize;
    for i in 0..nent {
        put32(dst, 32 + e * 8, entries[i * 2]);
        put32(dst, 32 + e * 8 + 4, entries[i * 2 + 1]);
        e += 1;
    }
    let mut ho = 32 + e * 8;
    for &s in cap_slots {
        put64(dst, ho, s);
        ho += 8;
    }
    true
}

fn put32(b: &mut [u8], o: usize, v: u32) { if o + 4 <= b.len() { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); } }
fn put64(b: &mut [u8], o: usize, v: u64) { if o + 8 <= b.len() { b[o..o + 8].copy_from_slice(&v.to_le_bytes()); } }
