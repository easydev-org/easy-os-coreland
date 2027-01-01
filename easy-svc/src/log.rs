//! Typed client for the structured log ring served by `consoled` (`IF_CONSOLE`).
//!
//! Wire protocol (see `consoled/src/lib.rs`):
//!   * `OP_LOG` (4): word0 = `level<<56 | tag<<32 | len`, words1..4 = inline
//!     message bytes (up to 24) -> 1 (entry appended to the ring + serial);
//!   * `OP_LOG_READ` (5): word0 = index (0 = oldest retained) -> header
//!     `level<<56 | tag<<32 | len`;
//!   * `OP_LOG_GET` (6): word0 = `index<<4 | word` -> 8 message bytes.
//!
//! ```ignore
//! let log = LogClient::from_slot(console_slot)?;
//! log.info(7, b"service started");
//! let e = log.get(0);            // oldest retained entry
//! ```

use crate::errno;
use crate::session::Reply;
use easyrt::safe::Endpoint;

pub const OP_LOG: u32 = 4;
pub const OP_LOG_READ: u32 = 5;
pub const OP_LOG_GET: u32 = 6;
/// Maximum message bytes per entry (must match `consoled::LOG_MSG_MAX`).
pub const LOG_MSG_MAX: usize = 24;

/// Log severity (0 = debug, 1 = info, 2 = warn, 3 = error).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Level { Debug = 0, Info = 1, Warn = 2, Error = 3 }

/// One decoded structured log entry.
#[derive(Clone, Copy, Debug)]
pub struct LogEntry {
    pub level: u8,
    pub tag: u32,
    pub len: u8,
    pub msg: [u8; LOG_MSG_MAX],
}

impl LogEntry {
    /// Message bytes.
    pub fn message(&self) -> &[u8] { &self.msg[..self.len as usize] }
}

/// Typed client over a `consoled` endpoint capability.
pub struct LogClient {
    ep: Endpoint,
}

impl LogClient {
    /// Wrap an endpoint capability granted as `IF_CONSOLE`.
    pub fn new(ep: Endpoint) -> LogClient { LogClient { ep } }
    /// Borrow a console endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<LogClient, u32> {
        Endpoint::borrow_slot(slot).map(LogClient::new).map_err(|_| errno::EINVAL)
    }

    /// Append one entry (level, numeric tag, message up to 24 bytes).
    pub fn log(&self, level: Level, tag: u32, msg: &[u8]) -> Result<(), u32> {
        let n = msg.len().min(LOG_MSG_MAX);
        let w0 = ((level as u64) << 56) | (((tag as u64) & 0xffffff) << 32) | (n as u64);
        let mut words = [0u64; 4];
        for i in 0..n { words[i / 8] |= (msg[i] as u64) << ((i % 8) * 8); }
        let m = self.ep.call(OP_LOG as u64, &[w0, words[0], words[1], words[2]]);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(()) }
    }
    pub fn debug(&self, tag: u32, msg: &[u8]) -> Result<(), u32> { self.log(Level::Debug, tag, msg) }
    pub fn info(&self, tag: u32, msg: &[u8]) -> Result<(), u32> { self.log(Level::Info, tag, msg) }
    pub fn warn(&self, tag: u32, msg: &[u8]) -> Result<(), u32> { self.log(Level::Warn, tag, msg) }
    pub fn error(&self, tag: u32, msg: &[u8]) -> Result<(), u32> { self.log(Level::Error, tag, msg) }

    /// Read entry `idx` (0 = oldest retained). None when out of range.
    pub fn get(&self, idx: u64) -> Option<LogEntry> {
        let m = self.ep.call(OP_LOG_READ as u64, &[idx]);
        let r = Reply(m.word(0));
        if r.is_err() { return None; }
        let h = r.value();
        let len = (h & 0xff) as usize;
        let mut e = LogEntry { level: (h >> 56) as u8, tag: ((h >> 32) & 0xffffff) as u32, len: len as u8, msg: [0; LOG_MSG_MAX] };
        for wi in 0..(len.div_ceil(8)) {
            let m = self.ep.call(OP_LOG_GET as u64, &[(idx << 4) | wi as u64]);
            let r = Reply(m.word(0));
            if r.is_err() { break; }
            let b = r.value().to_le_bytes();
            for k in 0..8 {
                let o = wi * 8 + k;
                if o < len { e.msg[o] = b[k]; }
            }
        }
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_and_constants() {
        assert_eq!(Level::Debug as u8, 0);
        assert_eq!(Level::Info as u8, 1);
        assert_eq!(Level::Warn as u8, 2);
        assert_eq!(Level::Error as u8, 3);
        assert_eq!(LOG_MSG_MAX, 24);
        assert_eq!((OP_LOG, OP_LOG_READ, OP_LOG_GET), (4, 5, 6));
    }
}
