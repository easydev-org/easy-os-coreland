//! console server logic (shared console output service).
//!
//! Protocol: Call(ep, label=op):
//!   OP_WRITE (1): MR0 = data VA (mapped frame in server VSpace),
//!                 MR1 = byte length -> reply bytes written
//!   OP_PUTSTR (2): MR0 = length (<= 32), MR1..MR4 = inline bytes -> reply len
//!   OP_FLUSH (3): -> 0
//!   OP_LOG (4): MR0 = level<<56 | tag<<32 | msg_len (<= 24), MR1..MR4 = inline
//!               msg bytes -> reply 1 (stored in the structured ring)
//!   OP_LOG_READ (5): MR0 = index (0 = oldest) -> reply = level<<56 | tag<<32 | len
//!   OP_LOG_GET (6): MR0 = index<<4 | word (0..3) -> reply = 8 message bytes

#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

pub const OP_WRITE: u32 = 1;
pub const OP_PUTSTR: u32 = 2;
pub const OP_FLUSH: u32 = 3;
/// Structured log entry (level 0=debug..3=error, tag id, up to 24 bytes msg).
pub const OP_LOG: u32 = 4;
/// Read one structured log entry header by index (oldest = 0).
pub const OP_LOG_READ: u32 = 5;
/// Read 8 message bytes of a structured log entry: word0 = index<<4 | word.
pub const OP_LOG_GET: u32 = 6;

/// Maximum structured log entries kept in the ring.
pub const LOG_RING: usize = 64;
/// Maximum message bytes per structured log entry.
pub const LOG_MSG_MAX: usize = 24;

/// One structured log entry.
#[derive(Clone, Copy)]
pub struct LogEntry {
    pub level: u8,
    pub tag: u32,
    pub len: u8,
    pub msg: [u8; LOG_MSG_MAX],
}

const EMPTY_LOG: LogEntry = LogEntry { level: 0, tag: 0, len: 0, msg: [0; LOG_MSG_MAX] };

pub struct ConsoleSrv {
    /// Structured log ring (also printed to the serial console).
    pub log: [LogEntry; LOG_RING],
    /// Total entries written (saturating index of the newest entry).
    pub log_total: u64,
    /// Next ring slot to overwrite.
    pub log_next: usize,
}

impl ConsoleSrv {
    pub const fn new() -> ConsoleSrv {
        ConsoleSrv { log: [EMPTY_LOG; LOG_RING], log_total: 0, log_next: 0 }
    }
    /// Append one structured entry (also writes `[level:tag] msg` to the console).
    pub fn log_push(&mut self, level: u8, tag: u32, msg: &[u8]) {
        let n = msg.len().min(LOG_MSG_MAX);
        let mut e = EMPTY_LOG;
        e.level = level;
        e.tag = tag;
        e.len = n as u8;
        e.msg[..n].copy_from_slice(&msg[..n]);
        self.log[self.log_next] = e;
        self.log_next = (self.log_next + 1) % LOG_RING;
        self.log_total += 1;
        let lv: u8 = match level { 0 => b'D', 1 => b'I', 2 => b'W', _ => b'E' };
        e::console_write(b"[log "); e::console_put(lv); e::console_put(b':');
        let mut t = tag; let mut tb = [0u8; 8]; let mut ti = 8usize;
        if t == 0 { tb[0] = b'0'; ti = 7; } else { while t > 0 { ti -= 1; tb[ti] = b'0' + (t % 10) as u8; t /= 10; } }
        e::console_write(&tb[ti..]); e::console_write(b"] "); e::console_write(&e.msg[..n]);
        e::console_put(b'\n');
    }
    /// Read entry `idx` (0 = oldest retained). Returns None when out of range.
    pub fn log_get(&self, idx: u64) -> Option<LogEntry> {
        if idx >= self.log_total { return None; }
        let oldest = self.log_total.saturating_sub(LOG_RING as u64);
        if idx < oldest { return None; }
        let off = (idx - oldest) as usize;
        let start = if self.log_total <= LOG_RING as u64 { 0 } else { self.log_next };
        Some(self.log[(start + off) % LOG_RING])
    }
}

impl Server for ConsoleSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_WRITE => {
                    let va = req.word(0) as *const u8;
                    let len = req.word(1) as usize;
                    if va.is_null() || len == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        e::console_write(core::slice::from_raw_parts(va, len));
                        Ok(len as u64)
                    }
                }
                OP_PUTSTR => {
                    let n = req.word(0).min(32) as usize;
                    let mut buf = [0u8; 32];
                    for i in 0..n {
                        let k = i / 8;
                        let w = req.word(1 + k).to_le_bytes();
                        buf[i] = w[i % 8];
                    }
                    e::console_write(&buf[..n]);
                    Ok(n as u64)
                }
                OP_FLUSH => Ok(0),
                OP_LOG => {
                    let w0 = req.word(0);
                    let level = (w0 >> 56) as u8;
                    let tag = ((w0 >> 32) & 0xffffff) as u32;
                    let n = (w0 & 0xff).min(LOG_MSG_MAX as u64) as usize;
                    let mut msg = [0u8; LOG_MSG_MAX];
                    for i in 0..n {
                        let k = i / 8;
                        let w = req.word(1 + k).to_le_bytes();
                        msg[i] = w[i % 8];
                    }
                    self.log_push(level, tag, &msg[..n]);
                    Ok(1)
                }
                OP_LOG_READ => {
                    let idx = req.word(0);
                    match self.log_get(idx) {
                        Some(e) => Ok(((e.level as u64) << 56) | ((e.tag as u64) << 32) | (e.len as u64)),
                        None => Err(easy_svc::errno::ENOENT),
                    }
                }
                OP_LOG_GET => {
                    let w0 = req.word(0);
                    let idx = w0 >> 4;
                    let wi = (w0 & 0xf) as usize;
                    match self.log_get(idx) {
                        Some(e) if wi < LOG_MSG_MAX / 8 => {
                            let mut b = [0u8; 8];
                            let off = wi * 8;
                            for k in 0..8 { b[k] = e.msg[off + k]; }
                            Ok(u64::from_le_bytes(b))
                        }
                        _ => Err(easy_svc::errno::ENOENT),
                    }
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

pub fn run() -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[consoled] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, ConsoleSrv::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use easy_svc::{session, Request};

    fn req(op: u32, words: &[u64]) -> Request {
        let mut w = [0u64; easy_svc::ipc::MSG_WORDS];
        for (i, &v) in words.iter().enumerate() { w[i] = v; }
        Request { op, arg: w[0] as u32, words: w, nwords: words.len(), caps: [0; 3], ncaps: 0, badge: 0, info: 0 }
    }
    fn word(a: session::Action) -> u64 {
        match a { session::Action::Reply(r) => r.word(), _ => panic!("expected reply") }
    }

    #[test]
    fn flush_and_unknown() {
        let mut s = ConsoleSrv::new();
        assert_eq!(word(s.handle(req(OP_FLUSH, &[]))), 0);
        let r = word(s.handle(req(99, &[])));
        assert!(session::Reply(r).is_err());
        assert_eq!(session::Reply(r).errno(), easy_svc::errno::ENOSYS);
    }

    #[test]
    fn putstr_inline() {
        let mut s = ConsoleSrv::new();
        let msg = b"hi!";
        let mut pack = [0u8; 8];
        pack[..3].copy_from_slice(msg);
        let r = word(s.handle(req(OP_PUTSTR, &[3, u64::from_le_bytes(pack)])));
        assert_eq!(r, 3);
    }

    #[test]
    fn write_requires_ptr_and_len() {
        let mut s = ConsoleSrv::new();
        let r = word(s.handle(req(OP_WRITE, &[0, 0])));
        assert_eq!(session::Reply(r).errno(), easy_svc::errno::EINVAL);
    }

    #[test]
    fn write_from_buffer() {
        let mut s = ConsoleSrv::new();
        let data = b"hello-console\n";
        let va = data.as_ptr() as u64;
        let r = word(s.handle(req(OP_WRITE, &[va, data.len() as u64])));
        assert_eq!(r, data.len() as u64);
    }
}
