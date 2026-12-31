//! console server logic (shared console output service).
//!
//! Protocol: Call(ep, label=op):
//!   OP_WRITE (1): MR0 = data VA (mapped frame in server VSpace),
//!                 MR1 = byte length -> reply bytes written
//!   OP_PUTSTR (2): MR0 = length (<= 32), MR1..MR4 = inline bytes -> reply len
//!   OP_FLUSH (3): -> 0

#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

pub const OP_WRITE: u32 = 1;
pub const OP_PUTSTR: u32 = 2;
pub const OP_FLUSH: u32 = 3;

pub struct ConsoleSrv;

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
    session::serve(ep, rep, ConsoleSrv)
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
        let mut s = ConsoleSrv;
        assert_eq!(word(s.handle(req(OP_FLUSH, &[]))), 0);
        let r = word(s.handle(req(99, &[])));
        assert!(session::Reply(r).is_err());
        assert_eq!(session::Reply(r).errno(), easy_svc::errno::ENOSYS);
    }

    #[test]
    fn putstr_inline() {
        let mut s = ConsoleSrv;
        let msg = b"hi!";
        let mut pack = [0u8; 8];
        pack[..3].copy_from_slice(msg);
        let r = word(s.handle(req(OP_PUTSTR, &[3, u64::from_le_bytes(pack)])));
        assert_eq!(r, 3);
    }

    #[test]
    fn write_requires_ptr_and_len() {
        let mut s = ConsoleSrv;
        let r = word(s.handle(req(OP_WRITE, &[0, 0])));
        assert_eq!(session::Reply(r).errno(), easy_svc::errno::EINVAL);
    }

    #[test]
    fn write_from_buffer() {
        let mut s = ConsoleSrv;
        let data = b"hello-console\n";
        let va = data.as_ptr() as u64;
        let r = word(s.handle(req(OP_WRITE, &[va, data.len() as u64])));
        assert_eq!(r, data.len() as u64);
    }
}
