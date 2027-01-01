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

    /// Raw event word (for callers that keep the packed representation).
    pub fn read_raw(&self) -> Option<u64> {
        match self.call(OP_READ, 0) { Ok(0) | Err(_) => None, Ok(w) => Some(w) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_roundtrip() {
        let e = InputEvent { ty: 1, code: 30, value: -1 };
        assert_eq!(InputEvent::from_word(e.to_word()), Some(e));
        let e2 = InputEvent { ty: 2, code: 0, value: 120 };
        assert_eq!(InputEvent::from_word(e2.to_word()), Some(e2));
        assert_eq!(InputEvent::from_word(0), None);
    }
}
