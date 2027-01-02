//! Capability slot management and object creation on the seL4 ABI.
//!
//! A server receives a large root CNode from init and a boot Untyped
//! capability; it allocates its own objects (endpoints, notifications, frames,
//! reply objects, child TCBs) with `Untyped_Retype` into its own CNode slots.

use core::sync::atomic::{AtomicU64, Ordering};
use easyrt as e;

/// First slot easy-svc hands out for dynamic objects. Slots 0..=15 are the
/// seL4 initial caps; init-granted capabilities (endpoints, untyped, ...) are
/// placed by init at fixed slots starting at [`STARTUP_CAP_BASE`].
pub const DYNAMIC_SLOT_BASE: u64 = 64;
/// Init places service interface capabilities at this slot base (slot = base
/// + interface index), matching the startup page cap table.
pub const STARTUP_CAP_BASE: u64 = 16;

/// Monotonic slot allocator for this thread/service.
pub struct SlotPool {
    next: u64,
}
impl SlotPool {
    pub const fn new() -> Self { SlotPool { next: DYNAMIC_SLOT_BASE } }
    pub fn alloc(&mut self) -> u64 {
        let s = self.next;
        self.next += 1;
        s
    }
    pub fn reserve(&mut self, n: u64) -> u64 {
        let s = self.next;
        self.next += n;
        s
    }
}

static NEXT_SLOT: AtomicU64 = AtomicU64::new(DYNAMIC_SLOT_BASE);

/// When non-zero, `create` allocates only from this untyped capability slot
/// (a per-service arena) instead of scanning all RAM untypeds. `init` sets it
/// around child-service construction so every object of a service (VSpace,
/// CNode, image/stack/arena Frames, PageTables, TCB, SC, child untyped) is
/// carved from that service's arena and can be reclaimed atomically with
/// `CNode_Revoke` on the arena capability.
static ACTIVE_UNTYPED: AtomicU64 = AtomicU64::new(0);

/// Route object creation to `slot` (0 = normal boot-untyped scan).
pub fn set_active_untyped(slot: u64) {
    ACTIVE_UNTYPED.store(slot, Ordering::Relaxed);
}
/// Current arena untyped slot (0 = none).
pub fn active_untyped() -> u64 {
    ACTIVE_UNTYPED.load(Ordering::Relaxed)
}

/// Reset the monotonic slot allocator down to `min` after a service's object
/// arena was revoked (all slots >= `min` are then free). `alloc_slot` still
/// skips occupied slots, so a leaked slot above `min` is never overwritten.
pub fn reset_slot_allocator(min: u64) {
    let min = min.max(DYNAMIC_SLOT_BASE);
    let cur = NEXT_SLOT.load(Ordering::Relaxed);
    if min < cur { NEXT_SLOT.store(min, Ordering::Relaxed); }
}

/// Next slot the allocator would hand out (used by init to record the
/// permanent-capability boundary before spawning children).
pub fn next_slot() -> u64 {
    NEXT_SLOT.load(Ordering::Relaxed)
}
/// Advance the allocator so the next dynamic slot is at least `slot`.
pub fn bump_slot_allocator(slot: u64) {
    let cur = NEXT_SLOT.load(Ordering::Relaxed);
    if slot > cur { NEXT_SLOT.store(slot, Ordering::Relaxed); }
}

/// True when a slot currently holds a capability (DebugCapIdentify != 0).
pub unsafe fn slot_occupied(slot: u64) -> bool { e::debug_cap_identify(slot) != 0 }

/// Allocate a fresh slot from the process-wide allocator, skipping slots
/// already occupied (e.g. init's boot payload Frame caps or init-granted
/// interface caps live at low slots and must never be overwritten).
pub fn alloc_slot() -> u64 {
    loop {
        let s = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
        if s == crate::ipc::RECV_SLOT { continue; }
        if !unsafe { slot_occupied(s) } { return s; }
    }
}
/// Allocate `n` contiguous free slots; returns the first.
pub fn alloc_slots(n: u64) -> u64 {
    let n = n.max(1);
    loop {
        let s = NEXT_SLOT.fetch_add(n, Ordering::Relaxed);
        if s <= crate::ipc::RECV_SLOT && crate::ipc::RECV_SLOT < s + n {
            // Never let a contiguous run swallow the reserved receive slot.
            NEXT_SLOT.store(crate::ipc::RECV_SLOT + 1, Ordering::Relaxed);
            continue;
        }
        let mut ok = true;
        for i in 0..n {
            if unsafe { slot_occupied(s + i) } { ok = false; break; }
        }
        if ok { return s; }
    }
}

/// DebugCapIdentify tag for an untyped capability (seL4 `untyped_cap`).
pub const CAP_KIND_UNTYPED: u64 = 2;

/// Every RAM untyped capability granted to this task, in discovery order.
/// Combines the BootInfo untyped list (init's legacy range) with every other
/// untyped cap listed in the startup page (a service declaring more than one
/// `untyped` requirement, e.g. linuxserver with 512 MiB + 256 MiB, must be
/// able to allocate from all of them, not just the first). Returns
/// `(slot, size_bits)` pairs; `size_bits` is 0 when unknown (e.g. an untyped
/// found through the startup page whose slot is not in BootInfo; its real
/// size is still in the cap, and `untyped_retype` works regardless).
pub fn untyped_list() -> ([(u64, u64); 16], usize) {
    let mut out = [(0u64, 0u64); 16];
    let mut n = 0usize;
    let mut add = |slot: u64, bits: u64| {
        if slot == 0 || n >= out.len() { return; }
        for k in 0..n { if out[k].0 == slot { return; } }
        out[n] = (slot, bits);
        n += 1;
    };
    unsafe {
        let (start, end) = e::bootinfo_region(e::BI_UNTYPED);
        let cnt = (end.saturating_sub(start)).min(e::MAX_NUM_BOOTINFO_UNTYPED_CAPS as u64) as usize;
        for i in 0..cnt {
            let (_, bits, dev) = e::bootinfo_untyped_desc(i);
            if !dev { add(start + i as u64, bits); }
        }
    }
    // Startup page caps: every granted cap is listed; untyped caps are
    // identified by the seL4 cap kind word (2 == untyped_cap).
    if let Some((_, _, ncaps)) = crate::startup::header() {
        for i in 0..ncaps.min(crate::startup::MAX_CAPS) {
            let slot = match crate::startup::cap_slot(i) { Some(s) if s != 0 => s, _ => continue };
            if unsafe { e::debug_cap_identify(slot) } == CAP_KIND_UNTYPED {
                add(slot, 0);
            }
        }
    }
    (out, n)
}

/// Find the boot untyped capability: the largest non-device RAM untyped
/// granted to this task (BootInfo first, then startup-page untypeds).
pub fn boot_untyped() -> u64 {
    let (list, n) = untyped_list();
    let mut best = 0u64;
    let mut best_bits = 0u64;
    for i in 0..n {
        let (slot, bits) = list[i];
        // Prefer the largest untyped with a known size; fall back to any.
        if bits > best_bits || (best == 0 && bits == 0) { best_bits = bits; best = slot; }
    }
    if best != 0 { return best; }
    unsafe {
        let (start, _) = e::bootinfo_region(e::BI_UNTYPED);
        start
    }
}

/// Retype one object of `ty` (seL4 object type) with `size_bits` from a boot
/// untyped into a fresh slot in our root CNode. Returns the slot.
///
/// seL4 tracks the used prefix per untyped capability (`freeIndex`), so once
/// the largest untyped is exhausted `Untyped_Retype` returns
/// `NotEnoughMemory`; try the remaining RAM untypeds in descending size order
/// before giving up (a service with a small declared untyped still gets its
/// objects from whichever untyped has room).
pub unsafe fn create(ty: u64, size_bits: u64) -> Result<u64, e::Error> {
    let slot = alloc_slot();
    let arena = ACTIVE_UNTYPED.load(Ordering::Relaxed);
    if arena != 0 {
        return match e::untyped_retype(arena, ty, size_bits, e::SELF_CNODE, 0, 0, slot, 1) {
            Ok(()) => Ok(slot),
            Err(er) => Err(er),
        };
    }
    let (list, n) = untyped_list();
    let mut tried = [false; 16];
    let mut last = e::Error::NotEnoughMemory;
    loop {
        // Pick the largest untried RAM untyped that is at least big enough.
        // BootInfo untypeds carry their size bits; startup-page untypeds have
        // bits == 0 (unknown) and are tried last (the kernel rejects a retype
        // that does not fit with NotEnoughMemory / InvalidArgument).
        let mut pick = usize::MAX;
        let mut pick_bits = 0u64;
        let mut pick_unknown = false;
        for i in 0..n.min(tried.len()) {
            if tried[i] { continue; }
            let (_, bits) = list[i];
            if bits == 0 {
                if pick == usize::MAX && !pick_unknown { pick = i; pick_unknown = true; }
                continue;
            }
            if bits < size_bits || bits <= pick_bits { continue; }
            pick_bits = bits; pick = i; pick_unknown = false;
        }
        if pick == usize::MAX { return Err(last); }
        tried[pick] = true;
        let (ut, _) = list[pick];
        match e::untyped_retype(ut, ty, size_bits, e::SELF_CNODE, 0, 0, slot, 1) {
            Ok(()) => return Ok(slot),
            Err(er) => last = er,
        }
    }
}

/// Allocate an object from the permanent boot untypeds even while a service
/// arena is active (`create` would otherwise carve it from the arena and the
/// object would be destroyed with the service on restart). Used for shared
/// capabilities: interface endpoints, per-service request/reply/fault objects.
pub unsafe fn create_perm(ty: u64, size_bits: u64) -> Result<u64, e::Error> {
    let saved = ACTIVE_UNTYPED.swap(0, Ordering::Relaxed);
    let r = create(ty, size_bits);
    ACTIVE_UNTYPED.store(saved, Ordering::Relaxed);
    r
}
pub unsafe fn create_endpoint_perm() -> Result<u64, e::Error> { create_perm(e::OT_ENDPOINT, e::ENDPOINT_BITS as u64) }
pub unsafe fn create_reply_perm() -> Result<u64, e::Error> { create_perm(e::OT_REPLY, e::REPLY_BITS as u64) }

pub unsafe fn create_endpoint() -> Result<u64, e::Error> { create(e::OT_ENDPOINT, e::ENDPOINT_BITS as u64) }
pub unsafe fn create_notification() -> Result<u64, e::Error> { create(e::OT_NOTIFICATION, e::NOTIFICATION_BITS as u64) }
pub unsafe fn create_reply() -> Result<u64, e::Error> { create(e::OT_REPLY, e::REPLY_BITS as u64) }

/// Configure a SchedContext via the root core's `SchedControl` capability
/// (BootInfo `BI_SCHEDCONTROL` range). Budget/period are in microseconds.
pub unsafe fn configure_sc(sc: u64, budget_us: u64, period_us: u64) -> Result<(), e::Error> {
    let sc0 = e::bi(e::BI_SCHEDCONTROL);
    e::sched_control_configure_flags(sc0, sc, budget_us, period_us, 0, 0, 0)
}

/// seL4 `ASIDPool_Assign`: assign an ASID from our initial pool to the VSpace
/// root cap in `vspace_slot`, writing the updated (mapped) cap back into that
/// slot. Required before deriving/copying a VSpace cap or attaching it to a TCB.
pub unsafe fn assign_asid(vspace_slot: u64) -> Result<(), e::Error> {
    e::asid_pool_assign(e::ASIDPOOL_SLOT, vspace_slot)
}

/// seL4 `PageTable_Map` for the architecture's page-table object type.
/// `level` (x86_64 only) selects PDPT (1), PageDirectory (2) or PageTable (3);
/// aarch64/riscv use the architecture's single PageTable object type and the
/// kernel's lookupPTSlot auto-level install.
#[cfg(target_arch = "x86_64")]
pub unsafe fn pt_map(table: u64, vspace: u64, va: u64, level: u8) -> Result<(), e::Error> {
    let label = match level {
        1 => e::arch_labels::INV_X86PDPTMAP,
        2 => e::arch_labels::INV_X86PAGEDIRECTORYMAP,
        _ => e::arch_labels::INV_X86PAGETABLEMAP,
    };
    e::invoke(table, label, &[va, 0], &[vspace])
}
#[cfg(target_arch = "aarch64")]
pub unsafe fn pt_map(table: u64, vspace: u64, va: u64, _level: u8) -> Result<(), e::Error> {
    e::invoke(table, e::arch_labels::INV_ARMPAGETABLEMAP, &[va, 0], &[vspace])
}
#[cfg(target_arch = "riscv64")]
pub unsafe fn pt_map(table: u64, vspace: u64, va: u64, _level: u8) -> Result<(), e::Error> {
    e::invoke(table, e::arch_labels::INV_RISCVPAGETABLEMAP, &[va, 0], &[vspace])
}

/// Create one PageTable object at the given x86 level (ignored on aarch64 /
/// riscv64, whose PageTable object has no fixed level).
pub unsafe fn create_pagetable(level: u8) -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = match level {
        1 => e::OT_X86_PDPT,
        2 => e::OT_X86_PAGE_DIRECTORY,
        _ => e::OT_X86_PAGE_TABLE,
    };
    #[cfg(target_arch = "aarch64")]
    let ty = { let _ = level; e::OT_ARM_PAGE_TABLE };
    #[cfg(target_arch = "riscv64")]
    let ty = { let _ = level; e::OT_RISCV_PAGE_TABLE };
    create(ty, 12)
}

/// Ensure the leaf page-table path for `va` exists in `vspace` (seL4 explicit
/// PageTable model: `Page_Map` never allocates intermediate tables). Existing
/// tables at a level answer DeleteFirst, meaning that level is already
/// present; only freshly created objects that are still unmapped are deleted.
pub unsafe fn ensure_leaf_tables(vspace: u64, va: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        for level in 1u8..=3 {
            if let Ok(pt) = create_pagetable(level) {
                if pt_map(pt, vspace, va, level).is_err() { let _ = delete(pt); }
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // auto-level: first free level along L0 -> L1 -> L2 -> L3
        for _ in 0..3 {
            if let Ok(pt) = create_pagetable(3) {
                if pt_map(pt, vspace, va, 3).is_err() { let _ = delete(pt); }
            }
        }
    }
    #[cfg(target_arch = "riscv64")]
    {
        // auto-level: L1 in root, L0 in an existing L1
        for _ in 0..2 {
            if let Ok(pt) = create_pagetable(3) {
                if pt_map(pt, vspace, va, 3).is_err() { let _ = delete(pt); }
            }
        }
    }
}

/// seL4 `Page_Map` with explicit PageTable creation: create the leaf path
/// one level at a time (PDPT/PD/PT on x86_64; auto-level on aarch64/riscv64)
/// until the kernel's lookupPTSlot reaches the frame's own page size. The
/// kernel never allocates intermediate page tables implicitly on Page_Map.
pub unsafe fn frame_map(frame: u64, vspace: u64, vaddr: u64, rights: u64, attrs: u64) -> Result<(), e::Error> {
    let mut last = Ok(());
    // Page_Map stops at the frame's own page size: 4 KiB needs PDPT+PD+PT,
    // 2 MiB needs PDPT+PD only (creating a PT under the PD conflicts with the
    // huge leaf and returns InvalidArgument — issue #8: FsClient bulk frame).
    #[cfg(target_arch = "x86_64")]
    let (max_attempts, last_level) = (3u8, 3u8);
    #[cfg(not(target_arch = "x86_64"))]
    let (max_attempts, _last_level) = (4u8, 3u8);
    for attempt in 0..=max_attempts {
        match e::frame_map(frame, vspace, vaddr, rights, attrs) {
            Ok(()) => return Ok(()),
            Err(e::Error::FailedLookup) => {
                last = Err(e::Error::FailedLookup);
                if attempt == max_attempts { break; }
                #[cfg(target_arch = "x86_64")]
                let level = (attempt + 1).min(last_level);
                #[cfg(not(target_arch = "x86_64"))]
                let level = 3u8;
                if let Ok(pt) = create_pagetable(level) {
                    if pt_map(pt, vspace, vaddr, level).is_err() { let _ = delete(pt); }
                }
            }
            Err(e) => return Err(e),
        }
    }
    last
}

/// Create a fresh VSpace root and assign it an ASID from the initial pool.
pub unsafe fn create_vspace(vty: u64, vsize: u64) -> Result<u64, e::Error> {
    let v = create(vty, vsize)?;
    assign_asid(v)?;
    Ok(v)
}

/// seL4 x86 IRQControl_GetIOAPIC: issue an IRQHandler for an IOAPIC pin
/// (`irq` is relative to irq_user_min, i.e. the vector minus 40).
#[cfg(target_arch = "x86_64")]
pub unsafe fn issue_irq_ioapic(
    root: u64, index: u64, depth: u64,
    ioapic: u64, pin: u64, level: u64, polarity: u64, irq: u64,
) -> Result<(), e::Error> {
    e::irq_control_get_ioapic(index, depth, ioapic, pin, level, polarity, irq, root)
}

/// seL4 x86 IRQControl_GetMSI: issue an IRQHandler for an MSI vector.
#[cfg(target_arch = "x86_64")]
pub unsafe fn issue_irq_msi(
    root: u64, index: u64, depth: u64,
    pci_bus: u64, pci_dev: u64, pci_func: u64, handle: u64, irq: u64,
) -> Result<(), e::Error> {
    e::irq_control_get_msi(index, depth, pci_bus, pci_dev, pci_func, handle, irq, root)
}

/// seL4 x86 EPT PML4 object: create one (for a guest VSpace root).
#[cfg(target_arch = "x86_64")]
pub unsafe fn create_ept_pml4() -> Result<u64, e::Error> {
    create(e::OT_X86_EPT_PML4, 12)
}

/// seL4 VCPU object (x86/aarch64 with virtualization support).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub unsafe fn create_vcpu() -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_VCPU;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_VCPU;
    create(ty, 12)
}

/// Create a 4 KiB frame; returns its cap slot.
pub unsafe fn create_frame() -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_4K;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_SMALL_PAGE;
    #[cfg(target_arch = "riscv64")]
    let ty = e::OT_RISCV_4K_PAGE;
    create(ty, 12)
}

/// Create a 2 MiB large frame (seL4 `Frame` object type for 2^21 bytes);
/// returns its cap slot. Used for bulk data frames such as `FsClient`'s
/// session buffer (issue #8).
pub unsafe fn create_large_frame() -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_LARGE_PAGE;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_LARGE_PAGE;
    #[cfg(target_arch = "riscv64")]
    let ty = e::OT_RISCV_MEGA_PAGE;
    create(ty, 21)
}

/// Create `n` contiguous 4 KiB frames; returns the first slot.
pub unsafe fn create_frames(n: u64) -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_4K;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_SMALL_PAGE;
    #[cfg(target_arch = "riscv64")]
    let ty = e::OT_RISCV_4K_PAGE;
    let slot = alloc_slots(n);
    let ut = boot_untyped();
    e::untyped_retype(ut, ty, 12, e::SELF_CNODE, 0, 0, slot, n)?;
    Ok(slot)
}

/// Create a TCB + SchedContext pair for a new thread, configure its CSpace /
/// VSpace / IPC buffer and initial entry/stack. Returns the TCB cap slot.
pub unsafe fn create_thread(
    entry: u64, stack_top: u64,
    cspace: u64, vspace: u64, ipc_buffer: u64, ipc_frame: u64,
    sc: u64, fault_ep: u64, priority: u64,
) -> Result<u64, e::Error> {
    let tcb = create(e::OT_TCB, 0)?;
    e::tcb_configure(tcb, cspace, 0, vspace, 0, ipc_buffer, ipc_frame)?;
    e::tcb_set_sched_params(tcb, e::SELF_TCB, priority, priority, sc, fault_ep)?;
    e::tcb_write_registers(tcb, false, 3, &[entry, stack_top, 0x202])?;
    Ok(tcb)
}

/// Mint a copy of capability `src` into `dest` with `rights` (and optional
/// badge) in our root CNode.
pub unsafe fn mint(src: u64, dest: u64, rights: u64, badge: u64) -> Result<(), e::Error> {
    e::cnode_mint(dest, e::ROOT_DEPTH as u64, e::SELF_CNODE, src, e::ROOT_DEPTH as u64,
                  rights, badge, e::SELF_CNODE)
}

/// Move a capability between slots of our root CNode.
pub unsafe fn move_cap(src: u64, dest: u64) -> Result<(), e::Error> {
    e::cnode_move(dest, e::ROOT_DEPTH as u64, e::SELF_CNODE, src, e::ROOT_DEPTH as u64, e::SELF_CNODE)
}

/// Delete a capability slot.
pub unsafe fn delete(slot: u64) -> Result<(), e::Error> {
    e::cnode_delete(slot, e::ROOT_DEPTH as u64)
}

/// Retype one 4 KiB Frame from an arbitrary untyped (e.g. a device untyped
/// granted by init for an MMIO window) into a fresh slot.
pub unsafe fn create_frame_from(untyped: u64) -> Result<u64, e::Error> {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_4K;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_SMALL_PAGE;
    #[cfg(target_arch = "riscv64")]
    let ty = e::OT_RISCV_4K_PAGE;
    let slot = alloc_slot();
    e::untyped_retype(untyped, ty, 12, e::SELF_CNODE, 0, 0, slot, 1)?;
    Ok(slot)
}
