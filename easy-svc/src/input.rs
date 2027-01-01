//! Typed client for the coreland input service (`IF_INPUT`, virtio-inputd).
//!
//! Protocol (kept in sync with `virtio-inputd/src/main.rs`):
//!   * `OP_INFO` (0x30): -> `vendor | product << 16`
//!   * `OP_READ` (0x31): -> one 8-byte input event packed into the reply word
//!     (`type << 56 | code << 32 | value` low 24 bits signed), 0 = none
//!   * `OP_WAIT` (0x32): arg = timeout_us -> same as OP_READ (0 = no event)
//!
//! ```ignore
//! use easyrt::safe::Endpoint;
//! use easy_svc::input::InputClient;
//!
//! let ep = Endpoint::borrow_slot(startup::cap_slot(5).unwrap()).unwrap();
//! let input = InputClient::new(ep);
//! if let Some(ev) = input.read() { /* ev.type, ev.code, ev.value */ }
//! ```

use crate::errno;
use crate::session::Reply;
use easyrt::safe::Endpoint;

/// virtio-inputd protocol opcodes.
pub const OP_INFO: u32 = 0x30;
pub const OP_READ: u32 = 0x31;
pub const OP_WAIT: u32 = 0x32;
/// P2-3 input routing (multi-client): word0 = client badge ->
/// 0 = subscribed (events delivered to this client when it is focused),
/// ENOENT = not subscribed. The compositor calls it for each seat client.
pub const OP_SUBSCRIBE: u32 = 0x33;
/// Unsubscribe a client badge (word0 = badge) -> 0.
pub const OP_UNSUBSCRIBE: u32 = 0x34;
/// Set the keyboard/pointer focus (word0 = client badge, 0 = none) -> 0.
pub const OP_SET_FOCUS: u32 = 0x35;
/// Query the current focus -> badge (0 = none).
pub const OP_GET_FOCUS: u32 = 0x36;

/// One decoded input event (Linux `input_event` type/code/value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    /// Event type (`EV_KEY` = 1, `EV_REL` = 2, `EV_ABS` = 3, `EV_SYN` = 0).
    pub ty: u8,
    /// Event code (keycode / axis).
    pub code: u16,
    /// Event value (sign-extended 24-bit).
    pub value: i32,
}

impl InputEvent {
    /// Decode the packed reply word (`type << 56 | code << 32 | value`).
    pub fn from_word(w: u64) -> Option<InputEvent> {
        if w == 0 { return None; }
        let ty = (w >> 56) as u8;
        let code = ((w >> 32) & 0xffff) as u16;
        // value is a 24-bit signed field.
        let v = (w & 0xff_ffff) as u32;
        let value = if v & 0x80_0000 != 0 { (v | 0xff00_0000) as i32 } else { v as i32 };
        Some(InputEvent { ty, code, value })
    }
    /// Pack back into the wire word.
    pub fn to_word(self) -> u64 {
        ((self.ty as u64) << 56)
            | ((self.code as u64) << 32)
            | ((self.value as u32 & 0xff_ffff) as u64)
    }
}

/// Typed client over an `IF_INPUT` endpoint capability.
pub struct InputClient {
    ep: Endpoint,
}

impl InputClient {
    /// Wrap an endpoint capability granted as `IF_INPUT`.
    pub fn new(ep: Endpoint) -> InputClient { InputClient { ep } }

    /// Borrow an input endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<InputClient, u32> {
        Endpoint::borrow_slot(slot).map(InputClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, arg: u64) -> Result<u64, u32> {
        let m = if arg == 0 { self.ep.call(op as u64, &[]) } else { self.ep.call(op as u64, &[arg]) };
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Device ids word: `vendor | product << 16` (`OP_INFO`).
    pub fn info(&self) -> Result<u64, u32> { self.call(OP_INFO, 0) }

    /// Non-blocking read of one event; `None` when the queue is empty.
    pub fn read(&self) -> Option<InputEvent> {
        let w = self.call(OP_READ, 0).ok()?;
        InputEvent::from_word(w)
    }

    /// Blocking read with a timeout in microseconds; `None` on timeout.
    pub fn wait(&self, timeout_us: u64) -> Option<InputEvent> {
        let w = self.call(OP_WAIT, timeout_us.max(1)).ok()?;
        InputEvent::from_word(w)
    }

    /// Subscribe this client badge for routed input events (`OP_SUBSCRIBE`).
    pub fn subscribe(&self, badge: u64) -> Result<(), u32> {
        self.call(OP_SUBSCRIBE, badge).map(|_| ())
    }
    /// Unsubscribe this client badge (`OP_UNSUBSCRIBE`).
    pub fn unsubscribe(&self, badge: u64) -> Result<(), u32> {
        self.call(OP_UNSUBSCRIBE, badge).map(|_| ())
    }
    /// Give input focus to `badge` (0 = none) (`OP_SET_FOCUS`).
    pub fn set_focus(&self, badge: u64) -> Result<(), u32> {
        self.call(OP_SET_FOCUS, badge).map(|_| ())
    }
    /// Current focus badge (0 = none) (`OP_GET_FOCUS`).
    pub fn focus(&self) -> Result<u64, u32> {
        self.call(OP_GET_FOCUS, 0)
    }

    /// Raw event word (for callers that keep the packed representation).
    pub fn read_raw(&self) -> Option<u64> {
        match self.call(OP_READ, 0) { Ok(0) | Err(_) => None, Ok(w) => Some(w) }
    }
}

/// Host-testable multi-client input routing table (P2-3): clients subscribe
/// by badge, one client holds keyboard/pointer focus at a time. The
/// compositor drives it (subscribe/unsubscribe/set_focus) and each focused
/// client reads events from the input service; the table itself is pure
/// policy-free bookkeeping shared by all lators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputRoute {
    pub badge: u64,
    pub subscribed: bool,
}

pub struct InputRouter {
    clients: [InputRoute; 16],
    n: usize,
    focus: u64,
}

impl InputRouter {
    pub const fn new() -> InputRouter {
        InputRouter { clients: [InputRoute { badge: 0, subscribed: false }; 16], n: 0, focus: 0 }
    }
    /// Subscribe `badge`; returns false when the table is full.
    pub fn subscribe(&mut self, badge: u64) -> bool {
        if badge == 0 { return false; }
        for i in 0..self.n {
            if self.clients[i].badge == badge { self.clients[i].subscribed = true; return true; }
        }
        if self.n >= self.clients.len() { return false; }
        self.clients[self.n] = InputRoute { badge, subscribed: true };
        self.n += 1;
        true
    }
    /// Unsubscribe `badge`; returns false when it was not subscribed.
    pub fn unsubscribe(&mut self, badge: u64) -> bool {
        for i in 0..self.n {
            if self.clients[i].badge == badge && self.clients[i].subscribed {
                self.clients[i].subscribed = false;
                if self.focus == badge { self.focus = 0; }
                return true;
            }
        }
        false
    }
    /// Give focus to `badge` (0 clears); only a subscribed client can take
    /// focus. Returns the previous focus badge.
    pub fn set_focus(&mut self, badge: u64) -> Option<u64> {
        let prev = self.focus;
        if badge == 0 { self.focus = 0; return Some(prev); }
        if self.clients[..self.n].iter().any(|c| c.badge == badge && c.subscribed) {
            self.focus = badge;
            Some(prev)
        } else { None }
    }
    /// Current focus badge (0 = none).
    pub fn focus(&self) -> u64 { self.focus }
    /// Number of subscribed clients.
    pub fn subscribed(&self) -> usize { self.clients[..self.n].iter().filter(|c| c.subscribed).count() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn router_subscribe_focus() {
        let mut r = InputRouter::new();
        assert!(r.subscribe(7));
        assert!(r.subscribe(9));
        assert_eq!(r.subscribed(), 2);
        assert_eq!(r.set_focus(9), Some(0));
        assert_eq!(r.focus(), 9);
        assert_eq!(r.set_focus(11), None); // not subscribed
        assert!(r.unsubscribe(9));
        assert_eq!(r.focus(), 0);
        assert_eq!(r.subscribed(), 1);
        assert_eq!(r.set_focus(0), Some(0));
        assert!(r.subscribe(7)); // idempotent
        assert_eq!(r.subscribed(), 1);
    }

    #[test]
    fn event_roundtrip() {
        let e = InputEvent { ty: 1, code: 30, value: -1 };
        assert_eq!(InputEvent::from_word(e.to_word()), Some(e));
        let e2 = InputEvent { ty: 2, code: 0, value: 120 };
        assert_eq!(InputEvent::from_word(e2.to_word()), Some(e2));
        assert_eq!(InputEvent::from_word(0), None);
    }
}
