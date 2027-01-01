//! Page-fault policy abstraction.
//!
//! The generic address-space runtime can materialise a missing page from its
//! VMA (`mem::populate_page`), but *what a fault means to the guest* is an ABI
//! policy: Linux raises `SIGSEGV` (or commits an anonymous page), Windows
//! reports `STATUS_ACCESS_VIOLATION` / `PAGE_GUARD`, Darwin raises `EXC_BAD_ACCESS`,
//! a VMM may inject a guest fault. A lator implements [`FaultPolicy`] and hands
//! the runtime a decision for each fault; the runtime stays ABI-free.

/// One page fault reported by the kernel (fault endpoint).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaultEvent {
    /// Faulting virtual address (page-aligned by the runtime).
    pub addr: u64,
    /// True when the fault was caused by a write (or an instruction fetch is
    /// reported separately via `is_exec`).
    pub is_write: bool,
    /// True when the fault was an instruction fetch (NX / execute violation).
    pub is_exec: bool,
}

/// What the runtime should do after a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultAction {
    /// The faulting page is now mapped; resume the thread.
    Resolved,
    /// The page is a guard page: report a guard fault to the lator and clear
    /// the guard (Windows `PAGE_GUARD`, stack probes). The lator converts this
    /// into its own exception/status.
    Guard,
    /// The access is invalid for this VMA: raise the lator's fault signal
    /// (`SIGSEGV`, `STATUS_ACCESS_VIOLATION`, `EXC_BAD_ACCESS`, ...).
    Signal,
    /// The lator handled the fault itself (e.g. demand-commit, COW, userfault
    /// handler, VMM exit); resume or terminate per the lator's own state.
    Handled,
    /// Terminate the faulting thread/process.
    Kill,
}

/// A lator's page-fault policy. Called by the runtime before it tries to
/// materialise a page, so a lator can implement `PROT_NONE`, guard pages,
/// reserve/commit, lazy device mappings, or inject its own fault.
pub trait FaultPolicy {
    /// Decide how to treat `ev`. Returning `FaultAction::Resolved`/`Handled`
    /// means the policy already did whatever was needed (mapped a page, etc.);
    /// `Signal`/`Kill`/`Guard` short-circuit the generic materialiser.
    /// `Ok(FaultAction::Resolved)` from the default implementation asks the
    /// generic runtime to populate the page from its VMA.
    fn on_fault(&self, ev: FaultEvent) -> FaultAction;
}

/// Default policy: let the generic runtime materialise the page (Linux
/// demand paging); if there is no VMA the caller raises its own fault.
pub struct DemandPaging;

impl FaultPolicy for DemandPaging {
    fn on_fault(&self, _ev: FaultEvent) -> FaultAction { FaultAction::Resolved }
}

/// Decision helper for a fault on a VMA with guard/no-access flags (usable by
/// any lator's policy before it applies its own rules).
pub fn vma_fault_action(flags: u32, committed: bool, is_write: bool) -> FaultAction {
    use crate::mem::{VMA_GUARD, VMA_NOACCESS};
    if flags & VMA_GUARD != 0 { return FaultAction::Guard; }
    if flags & VMA_NOACCESS != 0 { return FaultAction::Signal; }
    if !committed {
        // Reserved-but-uncommitted page: a fault asks the lator to commit it
        // (Windows MEM_COMMIT semantics); the default is to treat it as a
        // normal demand page so Unix lators can ignore `committed`.
        let _ = is_write;
        return FaultAction::Resolved;
    }
    FaultAction::Resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_and_noaccess() {
        assert_eq!(vma_fault_action(crate::mem::VMA_GUARD, true, false), FaultAction::Guard);
        assert_eq!(vma_fault_action(crate::mem::VMA_NOACCESS, true, true), FaultAction::Signal);
        assert_eq!(vma_fault_action(0, true, true), FaultAction::Resolved);
        assert_eq!(vma_fault_action(0, false, true), FaultAction::Resolved);
    }
}
