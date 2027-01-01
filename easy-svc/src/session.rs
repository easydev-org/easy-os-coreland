//! Per-client session loop shared by all easyos seL4-ABI servers.
//!
//! Wire shape:
//!   request  = Call(endpoint, MessageInfo(label=op|flags, MR0=arg, MR1..=words), extra caps)
//!   reply    = one word: `Reply::ok(value)` | `Reply::err(errno)` (bit 63 = error)
//!
//! A server implements [`Server::handle`] and calls [`serve`] with the request
//! endpoint and a Reply object capability. The loop recycles the reply object
//! and never touches raw register conventions.

use crate::errno;
use crate::ipc::{self, Msg};
use easyrt as e;

/// Encoded service reply word.
#[derive(Clone, Copy)]
pub struct Reply(pub u64);
impl Reply {
    #[inline]
    pub const fn ok(v: u64) -> Reply { Reply(v & crate::proto::REPLY_VALUE_MASK) }
    #[inline]
    pub const fn err(code: u32) -> Reply { Reply(crate::proto::REPLY_ERR | code as u64) }
    #[inline]
    pub const fn word(self) -> u64 { self.0 }
    #[inline]
    pub const fn is_err(self) -> bool { self.0 & crate::proto::REPLY_ERR != 0 }
    #[inline]
    pub const fn value(self) -> u64 { self.0 & crate::proto::REPLY_VALUE_MASK }
    #[inline]
    pub const fn errno(self) -> u32 { (self.0 & 0xffff_ffff) as u32 }
}

/// A decoded request handed to a server.
#[derive(Clone, Copy)]
pub struct Request {
    pub op: u32,
    pub arg: u32,
    pub words: [u64; ipc::MSG_WORDS],
    pub nwords: usize,
    /// Installed capability CPtrs delivered with the request. seL4 installs
    /// transferred caps into the single receive slot, so `cap(0)` is
    /// [`ipc::RECV_SLOT`] when the message carried a non-unwrapped cap.
    pub caps: [u64; e::MSG_MAX_EXTRA_CAPS],
    pub ncaps: usize,
    /// Badge of the sending capability (for per-client demux).
    pub badge: u64,
    /// Raw seL4 MessageInfo of the request (carries capsUnwrapped + extraCaps
    /// bits; used by servers that authenticate an unwrapped badged admin cap).
    pub info: u64,
}
impl Request {
    pub fn word(&self, i: usize) -> u64 { if i < self.nwords { self.words[i] } else { 0 } }
    pub fn cap(&self, i: usize) -> u64 { if i < self.ncaps { self.caps[i] } else { 0 } }
    /// Badge of extra cap `i` when the sender passed a *badged* copy of the
    /// invoked endpoint itself (seL4 capsUnwrapped bit i). The kernel writes
    /// the badge into the receiver's `caps_or_badges[i]` and does not install
    /// a capability; a non-zero return means the caller holds a badged cap
    /// minted with `Grant` on this endpoint.
    pub fn unwrapped_badge(&self, i: usize) -> u64 {
        let unwrapped = e::mi_caps_unwrapped(self.info);
        if i < e::MSG_MAX_EXTRA_CAPS && (unwrapped >> i) & 1 != 0 {
            unsafe { e::ipc_buf_get(e::IPC_W_CAPS + i) }
        } else { 0 }
    }
}

/// What the server wants after handling a request.
pub enum Action {
    Reply(Reply),
    /// Reply and transfer capability CPtrs (from this server's own CSpace)
    /// back to the caller through the Reply object. The receiver's kernel
    /// receive slot (ipc::RECV_SLOT) will hold at most the first one.
    ReplyCaps(Reply, [u64; e::MSG_MAX_EXTRA_CAPS], usize),
    /// Reply with one word, transfer capability CPtrs and one extra data word
    /// (`extra`, MR1) for protocols that return a handle/token (memmgr lease).
    ReplyCapsWord(Reply, [u64; e::MSG_MAX_EXTRA_CAPS], usize, u64),
    Stop,
}

/// The single server abstraction: implement `handle`, and `serve` owns the
/// receive/reply loop and per-client demux via the message badge.
pub trait Server {
    fn handle(&mut self, req: Request) -> Action;
}

/// Run a server loop on `ep` using `reply_cap` as the per-request Reply object.
/// Returns only if `Action::Stop` is returned (or the endpoint is closed).
pub fn serve<S: Server>(ep: u64, reply_cap: u64, mut srv: S) -> ! {
    unsafe {
        // Capabilities sent by a client are installed into RECV_SLOT.
        ipc::set_recv_slot(e::SELF_CNODE, ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
    }
    loop {
        let m = unsafe { ipc::recv(ep, reply_cap) };
        let req = decode(&m);
        let action = srv.handle(req);
        // The kernel installs one transferred capability into RECV_SLOT. It
        // must be empty before the next receive can install another one, so
        // release any capability the handler left behind (unmap + delete).
        if m.ncaps > 0 {
            unsafe { release_recv_slot(); }
        }
        match action {
            Action::Reply(r) => unsafe { ipc::reply(reply_cap, 0, &[r.word()]) },
            Action::ReplyCaps(r, caps, n) => unsafe {
                let k = n.min(e::MSG_MAX_EXTRA_CAPS);
                ipc::reply_caps(reply_cap, 0, &[r.word()], &caps[..k]);
                // A cap transferred from our own receive slot (e.g. an
                // issued IRQHandler / IOPort) is a copy: the local slot stays
                // occupied and would block the next receive from installing a
                // new capability. Release it after the reply.
                if caps[..k].contains(&ipc::RECV_SLOT) { release_recv_slot(); }
            },
            Action::ReplyCapsWord(r, caps, n, extra) => unsafe {
                let k = n.min(e::MSG_MAX_EXTRA_CAPS);
                ipc::reply_caps(reply_cap, 0, &[r.word(), extra], &caps[..k]);
                if caps[..k].contains(&ipc::RECV_SLOT) { release_recv_slot(); }
            },
            Action::Stop => e::exit(0),
        }
    }
}

/// Unmap and delete whatever capability the kernel installed into RECV_SLOT
/// (a transferred Frame that the handler mapped at `ipc::RECV_FRAME_VA`).
pub unsafe fn release_recv_slot() {
    if crate::caps::slot_occupied(ipc::RECV_SLOT) {
        // Only Frame caps can be mapped; never invoke Page_Unmap on another
        // cap kind (an Endpoint cap would interpret the invocation as Send).
        if e::debug_cap_identify(ipc::RECV_SLOT) == 1 {
            let _ = e::frame_unmap(ipc::RECV_SLOT);
        }
        let _ = e::cnode_delete(ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
    }
}

/// Decode a `Msg` into a `Request`.
pub fn decode(m: &Msg) -> Request {
    let info = m.info;
    let op = e::mi_label(info) as u32;
    let mut words = [0u64; ipc::MSG_WORDS];
    let n = m.len.min(ipc::MSG_WORDS);
    for i in 0..n { words[i] = m.words[i]; }
    let mut caps = [0u64; e::MSG_MAX_EXTRA_CAPS];
    for i in 0..m.ncaps.min(e::MSG_MAX_EXTRA_CAPS) { caps[i] = m.caps[i]; }
    let arg = if n > 0 { words[0] as u32 } else { 0 };
    Request { op, arg, words, nwords: n, caps, ncaps: m.ncaps, badge: m.badge, info }
}

/// Convenience: build a reply from a `Result<u64, u32>`.
pub fn reply_result(r: Result<u64, u32>) -> Reply {
    match r {
        Ok(v) => Reply::ok(v),
        Err(code) => Reply::err(if code == 0 { errno::EINVAL } else { code }),
    }
}
