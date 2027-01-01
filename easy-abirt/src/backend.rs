//! Low-level mechanism backend implemented by each ABI server.
//!
//! The generic runtime in this crate (`mem`, `slot`, `timer`) calls through
//! this trait instead of depending on a particular server's `abi` module.

use crate::sync::SyncCell;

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
