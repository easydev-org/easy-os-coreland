//! Message / IPC helpers over the seL4 ABI.
//!
//! Wraps the low-level `easyrt` syscalls with a small ergonomic surface used
//! by all servers: a bounded request message, an optional reply capability,
//! and extra-capability transfer via the receive slot in the IPC buffer.

use easyrt as e;

/// Maximum inline words carried in a request (beyond that, use shared frames).
pub const MSG_WORDS: usize = 16;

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
    let info = e::mi_new(label, 0, caps.len() as u64, words.len() as u64);
    let _ = e::call(ep, info, words, caps);
    collect()
}

/// Send a reply through the Reply capability `reply_cap`.
pub unsafe fn reply(reply_cap: u64, label: u64, words: &[u64]) {
    let info = e::mi_new(label, 0, 0, words.len() as u64);
    e::reply_send(reply_cap, info, words, &[]);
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
    // Extra caps: on receive the kernel placed CPtrs in caps_or_badges[0..n].
    let nc = (e::mi_extra_caps(info) as usize).min(e::MSG_MAX_EXTRA_CAPS);
    for i in 0..nc { m.caps[i] = e::ipc_buf_get(e::IPC_W_CAPS + i); }
    m.ncaps = nc;
    m
}

/// Tell the kernel where to install capabilities sent with the next incoming
/// message (receive CNode / index / depth in this thread's IPC buffer).
pub unsafe fn set_recv_slot(cnode: u64, index: u64, depth: u64) {
    e::ipc_set_receive_slot(cnode, index, depth);
}

/// Try to look up an interface capability granted at `slot`.
pub unsafe fn has_cap(slot: u64) -> bool {
    matches!(e::debug_cap_identify(slot), 1..=17)
}
