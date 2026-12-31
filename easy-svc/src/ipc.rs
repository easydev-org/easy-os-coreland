//! Message / IPC helpers over the seL4 ABI.
//!
//! Wraps the low-level `easyrt` syscalls with a small ergonomic surface used
//! by all servers: a bounded request message, an optional reply capability,
//! and extra-capability transfer via the receive slot in the IPC buffer.

use easyrt as e;

/// Maximum inline words carried in a request (beyond that, use shared frames).
pub const MSG_WORDS: usize = 16;

/// The single receive-slot index every easy-svc server installs transferred
/// capabilities into (seL4 IPC buffer receiveIndex). It is reserved: the
/// dynamic slot allocator never hands it out for ordinary objects.
// Top slot of the 4096-entry root CNode. The kernel grants the root task's
// user image frames / paging caps sequentially after the initial caps in low
// slots; an init binary larger than ~100 KiB reaches slot 128, so the receive
// slot must sit at the end of the CNode (alloc_slot skips it).
pub const RECV_SLOT: u64 = 4095;

/// seL4 Page_Map rights word for read/write mappings.
#[allow(non_snake_case)]
pub const fn CAP_RW() -> u64 { easyrt::CAP_READ_WRITE }

/// A decoded service message.
#[derive(Clone, Copy)]
pub struct Msg {
    pub info: u64,
    pub len: usize,
    pub words: [u64; MSG_WORDS],
    /// Extra capability slots delivered with the message (up to 3).
    pub caps: [u64; e::MSG_MAX_EXTRA_CAPS],
    pub ncaps: usize,
    pub badge: u64,
}
impl Msg {
    pub fn empty() -> Msg {
        Msg { info: 0, len: 0, words: [0; MSG_WORDS], caps: [0; e::MSG_MAX_EXTRA_CAPS],
              ncaps: 0, badge: 0 }
    }
    pub fn label(&self) -> u64 { e::mi_label(self.info) }
    pub fn get(&self, i: usize) -> u64 { if i < self.len { self.words[i] } else { 0 } }
    pub fn arg(&self) -> u32 { self.get(0) as u32 }
    /// Badge of extra cap `i` when the sender passed a badged capability to
    /// the invoked endpoint itself (seL4 capsUnwrapped bit i). In that case
    /// the kernel writes the badge into the receiver's `caps_or_badges[i]`
    /// and does NOT install a capability into the receive slot.
    pub unsafe fn unwrapped_badge(&self, i: usize) -> u64 {
        let unwrapped = e::mi_caps_unwrapped(self.info);
        if i < e::MSG_MAX_EXTRA_CAPS && (unwrapped >> i) & 1 != 0 {
            e::ipc_buf_get(e::IPC_W_CAPS + i)
        } else { 0 }
    }
}

/// Send a message (Send) on `ep`.
pub unsafe fn send(ep: u64, label: u64, words: &[u64], caps: &[u64]) {
    let info = e::mi_new(label, 0, caps.len() as u64, words.len() as u64);
    e::send(ep, info, words, caps);
}

/// Non-blocking send.
pub unsafe fn nbsend(ep: u64, label: u64, words: &[u64], caps: &[u64]) {
    let info = e::mi_new(label, 0, caps.len() as u64, words.len() as u64);
    e::nbsend(ep, info, words, caps);
}

/// Call `ep` and decode the reply into a `Msg`. `reply_cap` is the Reply object
/// capability (0 when using the implicit reply path is not supported on MCS).
pub unsafe fn call(ep: u64, label: u64, words: &[u64], caps: &[u64]) -> Msg {
    // A reply may carry a capability back; seL4 installs it into our single
    // receive slot, so make sure that slot is configured before the Call.
    set_recv_slot(e::SELF_CNODE, RECV_SLOT, e::ROOT_DEPTH as u64);
    let info = e::mi_new(label, 0, caps.len() as u64, words.len() as u64);
    let _ = e::call(ep, info, words, caps);
    collect()
}

/// Send a reply through the Reply capability `reply_cap`.
pub unsafe fn reply(reply_cap: u64, label: u64, words: &[u64]) {
    let info = e::mi_new(label, 0, 0, words.len() as u64);
    e::reply_send(reply_cap, info, words, &[]);
}

/// Send a reply carrying extra capability CPtrs (seL4 capability transfer
/// through the Reply object: the sender lists its own CPtrs, the receiver
/// gets them installed into its receive slot).
pub unsafe fn reply_caps(reply_cap: u64, label: u64, words: &[u64], caps: &[u64]) {
    let info = e::mi_new(label, 0, caps.len() as u64, words.len() as u64);
    e::reply_send(reply_cap, info, words, caps);
}

/// Receive a message on `ep`, providing `reply_cap` for the reply phase.
pub unsafe fn recv(ep: u64, reply_cap: u64) -> Msg {
    let _ = e::recv_with_badge(ep, reply_cap);
    collect()
}

/// Non-blocking receive; returns `None` if no message is pending.
pub unsafe fn nb_recv(ep: u64, reply_cap: u64) -> Option<Msg> {
    let info = e::nb_recv(ep, reply_cap);
    if e::mi_length(info) == 0 && e::mi_label(info) == 0 { return None; }
    Some(collect())
}

/// Wait on a notification; returns the badge word.
pub unsafe fn wait_notification(ntfn: u64) -> u64 {
    e::Notification(ntfn).wait()
}

/// Collect the message currently in this thread's IPC buffer plus the badge
/// register into a `Msg`.
pub unsafe fn collect() -> Msg {
    let mut m = Msg::empty();
    let (info, n) = e::ipc_get_msg(&mut m.words[..]);
    m.info = info;
    m.len = n;
    m.badge = e::last_badge();
    // seL4 capability transfer semantics (kernel transferCaps/getReceiveSlots):
    //   * caps_or_badges[i] is written ONLY when extra cap i was unwrapped
    //     (a badged cap to the invoked endpoint) -> badge, not a CPtr.
    //   * every other transferred cap is installed into the receiver's single
    //     receive slot (receiveCNode/receiveIndex/receiveDepth). Because our
    //     protocol uses at most one installed cap per message, it is always at
    //     RECV_SLOT. The kernel does not write a CPtr back to the IPC buffer.
    let n = (e::mi_extra_caps(info) as usize).min(e::MSG_MAX_EXTRA_CAPS);
    let unwrapped = e::mi_caps_unwrapped(info);
    for i in 0..n {
        if (unwrapped >> i) & 1 == 0 {
            m.caps[0] = RECV_SLOT;
            m.ncaps = 1;
            break;
        }
    }
    m
}

/// Tell the kernel where to install capabilities sent with the next incoming
/// message (receive CNode / index / depth in this thread's IPC buffer).
pub unsafe fn set_recv_slot(cnode: u64, index: u64, depth: u64) {
    e::ipc_set_receive_slot(cnode, index, depth);
}

/// Map a capability received in the receive slot into this server's VSpace
/// at `va` with `rights` (CAP_READ / CAP_READ_WRITE). Returns the mapped VA.
/// `session::serve` unmaps and deletes RECV_SLOT after the request.
pub unsafe fn map_recv_frame(cap: u64, va: u64, rights: u64) -> Option<*mut u8> {
    if cap == 0 { return None; }
    // seL4 cap_tag: 1 = frame_cap (the only capability kind Page_Map accepts).
    if e::debug_cap_identify(cap) != 1 { return None; }
    if let Err(er) = crate::caps::frame_map(cap, e::SELF_VSPACE, va, rights, 0) {
        // A 2 MiB Frame (issue #8: bulk FsSession frame) cannot share a PD
        // slot with an earlier 4 KiB mapping at the same VA: the PD entry
        // holds a PT instead of the huge leaf. Retry in the next 2 MiB-aligned
        // windows so small and large frames can be interleaved.
        if er == e::Error::AlignmentError {
            let base = (va >> 21) << 21;
            for k in 1..8u64 {
                let cand = base + k * (2 << 20);
                if crate::caps::frame_map(cap, e::SELF_VSPACE, cand, rights, 0).is_ok() {
                    return Some(cand as *mut u8);
                }
            }
        }
        return None;
    }
    Some(va as *mut u8)
}

/// Run `f` with the request's transferred Frame cap mapped at `RECV_FRAME_VA`
/// (read/write when `write`, else read-only). The mapping is removed after `f`
/// returns; the cap itself is released by `session::serve`. Returns `None`
/// when no capability was delivered.
pub unsafe fn with_recv_frame<R>(
    req: &crate::session::Request, write: bool, f: impl FnOnce(*mut u8) -> R,
) -> Option<R> {
    let cap = req.cap(0);
    if cap == 0 { return None; }
    let rights = if write { easyrt::CAP_READ_WRITE } else { easyrt::CAP_READ };
    let va = map_recv_frame(cap, RECV_FRAME_VA, rights)?;
    let r = f(va);
    let _ = easyrt::frame_unmap(cap);
    Some(r)
}

/// Fixed per-request VA every easy-svc server maps a received Frame cap at
/// (Page_Map needs the same VA for any re-map; each request unmaps it before
/// the next receive installs a new cap into RECV_SLOT).
#[cfg(target_arch = "riscv64")]
pub const RECV_FRAME_VA: u64 = 0x2D_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const RECV_FRAME_VA: u64 = 0x7000_6000_0000;

/// Try to look up an interface capability granted at `slot`.
pub unsafe fn has_cap(slot: u64) -> bool {
    matches!(e::debug_cap_identify(slot), 1..=24)
}
