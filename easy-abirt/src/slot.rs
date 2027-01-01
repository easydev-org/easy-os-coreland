//! Capability-slot allocation with recycling.
//!
//! `easy_svc::caps::alloc_slot` is a monotonic counter that never reuses a
//! deleted slot; a guest pager allocates one dup Frame cap per mapped page and
//! deletes it on unmap/exit, so a long-lived session walks the counter past
//! the root CNode radix and CNode_Copy fails. Keep a free list of deleted slots
//! and hand them out first.

use alloc::vec::Vec;
use easyrt as rt;
use easy_svc::caps;

static mut FREE_SLOTS: Option<Vec<u64>> = None;
fn free_slots() -> &'static mut Vec<u64> {
    unsafe { if FREE_SLOTS.is_none() { FREE_SLOTS = Some(Vec::new()); } FREE_SLOTS.as_mut().unwrap() }
}

/// easyrt::safe::RECV_SLOT: easy-alloc installs the memmgr child-untyped cap
/// here when growing the server heap; keep it free.
pub const RESERVED_HEAP_RECV_SLOT: u64 = 128;

pub fn alloc() -> u64 {
    let fl = free_slots();
    while let Some(s) = fl.pop() {
        if s == easy_svc::ipc::RECV_SLOT || s == RESERVED_HEAP_RECV_SLOT { continue; }
        if unsafe { rt::debug_cap_identify(s) } == 0 { return s; }
    }
    loop {
        let s = unsafe { caps::alloc_slot() };
        if s == RESERVED_HEAP_RECV_SLOT || s == easy_svc::ipc::RECV_SLOT { continue; }
        return s;
    }
}

/// Delete the capability in `slot` and return the slot to the free list.
pub fn free(slot: u64) {
    if slot == 0 { return; }
    let _ = unsafe { rt::cnode_delete(slot, rt::ROOT_DEPTH as u64) };
    if slot == easy_svc::ipc::RECV_SLOT || slot == RESERVED_HEAP_RECV_SLOT { return; }
    if slot < easy_svc::caps::DYNAMIC_SLOT_BASE { return; }
    let fl = free_slots();
    if fl.len() < 1 << 19 { fl.push(slot); }
}

/// Retype a seL4 Notification into `slot` from the server's boot untyped.
/// Returns false when the retype fails (no untyped / strict build).
pub fn create_notification_at(slot: u64) -> bool {
    let ut = match easy_svc::caps::boot_untyped() { 0 => return false, u => u };
    unsafe {
        easyrt::untyped_retype(ut, easyrt::OT_NOTIFICATION, 6, easyrt::SELF_CNODE, 0, 0, slot, 1).is_ok()
    }
}
