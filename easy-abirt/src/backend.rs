//! Low-level mechanism backend implemented by each ABI server.
//!
//! The generic runtime in this crate (`mem`, `slot`, `timer`) calls through
//! this trait instead of depending on a particular server's `abi` module.

use crate::sync::SyncCell;

/// Which thread-pointer register a lator's ABI uses.
///
/// Linux/FreeBSD/illumos x86_64 and aarch64 use FS/TPIDR_EL0; Windows x86_64
/// uses GS for the TEB; Darwin aarch64 uses TPIDRRO_EL0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsReg {
    /// x86_64 FS_BASE / aarch64 TPIDR_EL0 / riscv64 s0 (the Linux `TLS_BASE`).
    Fs,
    /// x86_64 GS_BASE (Windows TEB).
    Gs,
    /// aarch64 TPIDRRO_EL0 (Darwin thread pointer); unsupported elsewhere.
    Tpidrro,
}

pub trait GuestBackend: Sync {
    // console / time
    fn console_write(&self, s: &[u8]);
    fn console_put(&self, c: u8);
    fn clock_ns(&self) -> u64;

    // frame mapping into the server's own VSpace (FRAME_MAP cache)
    fn map_frame(&self, slot: usize) -> Option<usize>;
    fn unmap_frame(&self, slot: usize) -> u64;
    fn map_shared(&self, slot: usize) -> Option<usize>;

    // capabilities / untyped
    fn cap_objid(&self, slot: usize) -> Option<u64>;
    fn cap_delete(&self, slot: usize);
    fn untyped_create(&self, pages: u64) -> Option<usize>;
    fn untyped_retype_frame_sized(&self, untyped: usize, off: u64, size: u64) -> Option<usize>;
    fn untyped_retype_frames(&self, untyped: usize, offset: u64, count: u64) -> Option<usize>;
    fn frame_create(&self) -> Option<usize>;

    // VSpace / Frame mapping into guest address spaces
    fn vspace_create(&self) -> Option<usize>;
    fn vspace_map_rights(&self, vspace: usize, frame: usize, va: u64, rights: u8) -> bool;
    fn vspace_map_range(&self, vspace: usize, frames: &[usize], va: u64, rights: u8) -> u64;
    fn vspace_unmap_va(&self, vspace: usize, va: u64) -> bool;
    fn vspace_unmap_range(&self, vspace: usize, va: u64, count: u64) -> u64;
    fn vspace_protect(&self, vspace: usize, va: u64, rights: u8) -> bool;

    // Thread-pointer register (FS on Linux, GS on Windows, TPIDRRO on Darwin).
    // The default implementation drives the seL4 TCB register interface
    // directly: `TCB_SetTLSBase` for FS, or read-modify-write of the logical
    // user context (frameRegisters ++ gpRegisters) for GS/TPIDRRO. Backends
    // that keep an extra cached copy can override it.
    fn set_tls_base(&self, tcb_slot: u64, base: u64, reg: TlsReg) -> bool {
        set_tls_base_default(tcb_slot, base, reg)
    }
}

/// Default `GuestBackend::set_tls_base`: `TCB_SetTLSBase` for [`TlsReg::Fs`],
/// full-context read-modify-write for the other registers (seL4 exposes
/// GS_BASE / TPIDRRO_EL0 as gpRegisters, not as a dedicated invocation).
pub fn set_tls_base_default(tcb_slot: u64, base: u64, reg: TlsReg) -> bool {
    use easyrt as rt;
    unsafe {
        match reg {
            TlsReg::Fs => rt::tcb_set_tls_base(tcb_slot, base).is_ok(),
            TlsReg::Gs | TlsReg::Tpidrro => {
                let mut ctx = [0u64; 64];
                let n = match rt::tcb_read_registers_into(tcb_slot, false, &mut ctx[..]) {
                    Ok(n) if n > 0 => n,
                    _ => return false,
                };
                // The extra GP register is the last word of the user context:
                // x86_64 gpRegisters = [FS_BASE, GS_BASE]; aarch64 gpRegisters
                // ends with TPIDRRO_EL0; riscv64 has no such register.
                let ok_arch = match reg {
                    TlsReg::Gs => cfg!(target_arch = "x86_64"),
                    TlsReg::Tpidrro => cfg!(target_arch = "aarch64"),
                    TlsReg::Fs => true,
                };
                if !ok_arch || n == 0 { return false; }
                ctx[n - 1] = base;
                rt::tcb_write_registers(tcb_slot, false, n as u64, &ctx[..n]).is_ok()
            }
        }
    }
}

static BACKEND: SyncCell<Option<&'static dyn GuestBackend>> = SyncCell::new(None);

/// Register the server's backend (once, before any runtime call).
pub fn set_backend(b: &'static dyn GuestBackend) {
    unsafe { *BACKEND.get() = Some(b); }
}

/// The registered backend.
#[inline]
pub fn backend() -> &'static dyn GuestBackend {
    unsafe { (*BACKEND.get()).expect("easy_abirt::backend not registered") }
}
