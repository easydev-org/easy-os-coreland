//! Kernel notification timer (easyos P1-2 extension).
//!
//! Creates a Notification, mints it with the fixed `TIMER_BADGE` and binds it
//! to the server's own TCB (`TCB_BindNotification`). Arming it
//! (`SYS_EXT_NTFN_TIMEOUT`) makes the kernel signal the notification after the
//! timeout, which cancels a blocking receive on any endpoint (seL4 sendSignal
//! Idle + bound TCB BlockedOnReceive) and wakes the server with the badge.
//! Used to block instead of yield-polling while guests sleep.

use crate::sync::SyncCell;
use easyrt as rt;

pub const TIMER_BADGE: u64 = 0x5449_4d45_52; // "TIMER"

struct TimerState {
    slot: u64,
    woke: bool,
}
static STATE: SyncCell<TimerState> = SyncCell::new(TimerState { slot: 0, woke: false });

fn st() -> &'static mut TimerState { unsafe { &mut *STATE.get() } }

/// Create + badge + bind the timer notification. Returns the cap slot, or
/// None when the kernel extension is unavailable (strict seL4 build).
pub fn init() -> Option<usize> {
    unsafe {
        // seL4 CNode_Mint requires an empty destination slot (an occupied
        // destination is DeleteFirst); CNode_Mutate in place is not allowed
        // either (issue #28: timer never activated in linuxserver). Retype the
        // Notification into `slot`, mint a badged copy into a second slot
        // (all rights + TIMER_BADGE), delete the unbadged original, then bind
        // the badged cap to our TCB.
        let slot = crate::slot::alloc();
        if !crate::slot::create_notification_at(slot) {
            crate::slot::free(slot);
            return None;
        }
        let badged = crate::slot::alloc();
        let rights = rt::CAP_READ | rt::CAP_WRITE | rt::CAP_GRANT;
        if rt::cnode_mint(badged, rt::ROOT_DEPTH as u64, rt::SELF_CNODE, slot,
                          rt::ROOT_DEPTH as u64, rights, TIMER_BADGE, rt::SELF_CNODE).is_err() {
            crate::slot::free(badged);
            crate::slot::free(slot);
            return None;
        }
        crate::slot::free(slot);
        if rt::tcb_bind_notification(rt::SELF_TCB, badged).is_err() {
            crate::slot::free(badged);
            return None;
        }
        st().slot = badged;
        Some(badged as usize)
    }
}

/// True when the timer notification is available.
pub fn available() -> bool { st().slot != 0 }

/// Arm the bound timer notification for `timeout_us` microseconds (0 = cancel).
pub fn arm_us(timeout_us: u64) -> bool {
    let slot = st().slot;
    if slot == 0 { return false; }
    unsafe { rt::ntfn_set_timeout(slot, timeout_us) == 0 }
}

/// Mark that the last blocking receive was woken by the timer (the caller
/// detects badge == TIMER_BADGE && empty message).
pub fn note_woke() { st().woke = true; }

/// Consume the timer-woke flag.
pub fn take_woke() -> bool {
    let s = st();
    let v = s.woke;
    s.woke = false;
    v
}
