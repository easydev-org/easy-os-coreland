//! Typed client for `virtio-rng` (`IF_RNG`, interface kind 10).
//!
//! Protocol: `OP_READ (0x40)` with `arg = length` and an extra Frame cap
//! carrying the destination buffer; reply = bytes read (one-word envelope).
//!
//! ```ignore
//! use easyrt::safe::{Frame, Rights, Untyped};
//! use easy_svc::rng::RngClient;
//!
//! let mut rng = RngClient::from_slot(slot)?;
//! let frame = rng.alloc_frame(&untyped)?;
//! let mut map = frame.map_self(VA, Rights::READ_WRITE, &untyped)?;
//! let n = rng.read(&mut map, 64)?;
//! let bytes = &map.bytes()[..n];
//! ```

use crate::errno;
use crate::session::Reply;
use easyrt::safe::{Endpoint, Frame, MappedFrame, Untyped};

/// `virtio-rng` opcode.
pub const OP_READ: u32 = 0x40;

/// Typed client over a `virtio-rng` request endpoint capability.
pub struct RngClient {
    ep: Endpoint,
}

impl RngClient {
    /// Wrap the endpoint granted for `IF_RNG`.
    pub fn new(ep: Endpoint) -> RngClient { RngClient { ep } }

    /// Borrow a virtio-rng endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<RngClient, u32> {
        Endpoint::borrow_slot(slot).map(RngClient::new).map_err(|_| errno::EINVAL)
    }

    /// Borrow the underlying endpoint (for callers that need the cap slot).
    pub fn endpoint(&self) -> &Endpoint { &self.ep }

    /// Allocate a 4 KiB Frame from `untyped` for random bytes.
    pub fn alloc_frame(&self, untyped: &Untyped) -> Result<Frame, u32> {
        untyped.retype_frame().map_err(|_| errno::ENOSPC)
    }

    /// Read up to `len` random bytes into the mapped Frame buffer; returns
    /// the number of bytes filled (`buf.bytes()[..n]`).
    pub fn read(&self, buf: &mut MappedFrame, len: usize) -> Result<usize, u32> {
        let cap = len.min(buf.len());
        if cap == 0 { return Ok(0); }
        let m = self.ep.call_with_caps(OP_READ as u64, &[cap as u64], &[buf.frame_cap().slot()]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        Ok((r.value() as usize).min(cap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opcode_stable() {
        assert_eq!(OP_READ, 0x40);
    }
}
