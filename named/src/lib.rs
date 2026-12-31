//! nameserver — shared name -> capability registry.
//!
//! Protocol (word-based; capability transfer is done by the caller's CNode
//! slot number in MR2 on bare metal, or via a VA in tests):
//!   OP_REGISTER (1): MR0 = name hash (u32), MR1 = name len, MR2 = cap slot
//!                    -> 1 / 0
//!   OP_RESOLVE  (2): MR0 = name hash -> 1 (cap installed by kernel into the
//!                    caller's receive slot on bare metal)
//!   OP_UNREGISTER (3): MR0 = name hash -> 1
//!   OP_LIST     (4): MR0 = max entries, extra cap 0 = data Frame
//!                   (u64 hashes written at offset 0) -> count written

#![no_std]
#![allow(unsafe_code)]

pub mod service;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

pub const OP_REGISTER: u32 = 1;
pub const OP_RESOLVE: u32 = 2;
pub const OP_UNREGISTER: u32 = 3;
pub const OP_LIST: u32 = 4;
pub const MAX_NAMES: usize = 32;

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Ent { used: bool, hash: u64, len: u64, cap: u64 }
const EMPTY: Ent = Ent { used: false, hash: 0, len: 0, cap: 0 };
static mut TABLE: [Ent; MAX_NAMES] = [EMPTY; MAX_NAMES];

pub struct NameSrv;
impl Server for NameSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_REGISTER => {
                    if req.word(2) == 0 { Err(easy_svc::errno::EINVAL) }
                    else {
                        let mut slot = None;
                        for i in 0..MAX_NAMES {
                            if !TABLE[i].used { slot = Some(i); break; }
                        }
                        if let Some(i) = slot {
                            TABLE[i] = Ent { used: true, hash: req.word(0), len: req.word(1), cap: req.word(2) };
                            Ok(1)
                        } else { Err(easy_svc::errno::ENOSPC) }
                    }
                }
                OP_UNREGISTER => {
                    for i in 0..MAX_NAMES {
                        if TABLE[i].used && TABLE[i].hash == req.word(0) { TABLE[i].used = false; }
                    }
                    Ok(1)
                }
                OP_LIST => {
                    let max = req.word(0) as usize;
                    let mut n = 0usize;
                    let mut hashes = [0u64; MAX_NAMES];
                    for i in 0..MAX_NAMES {
                        if TABLE[i].used && n < max {
                            hashes[n] = TABLE[i].hash;
                            n += 1;
                        }
                    }
                    if n == 0 { return session::Action::Reply(session::Reply::ok(0)); }
                    // The hash list travels through a caller Frame capability:
                    // seL4 tasks have private VSpaces, so a raw VA in MR0 would
                    // address the server's own address space.
                    match easy_svc::ipc::with_recv_frame(&req, true, |va| {
                        let out = core::slice::from_raw_parts_mut(va as *mut u64, n);
                        for k in 0..n { out[k] = hashes[k]; }
                    }) {
                        Some(()) => Ok(n as u64),
                        None => Err(easy_svc::errno::EINVAL),
                    }
                }
                OP_RESOLVE => {
                    for i in 0..MAX_NAMES {
                        if TABLE[i].used && TABLE[i].hash == req.word(0) { return session::Action::Reply(session::Reply::ok(1)); }
                    }
                    Err(easy_svc::errno::ENOENT)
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
    if ep == 0 || rep == 0 { e::console_write(b"[named] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, NameSrv)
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
    fn resp(a: session::Action) -> Result<u64, u32> {
        match a { session::Action::Reply(r) => if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }, _ => panic!() }
    }

    /// Zone-qualified names (POSIX gap 10.5, cross-zone resolution): the
    /// registry stores `zone::name` hashes so a name in one zone is not
    /// reachable as a bare name from another zone.
    #[test]
    fn zone_qualified_names() {
        let mut s = NameSrv;
        let h_a = easy_svc::name::zone_name_hash(b"zone-a", b"timer") as u64;
        let h_b = easy_svc::name::zone_name_hash(b"zone-b", b"timer") as u64;
        assert_ne!(h_a, h_b);
        assert_eq!(resp(s.handle(req(OP_REGISTER, &[h_a, 11, 42]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[h_a]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[h_b]))), Err(easy_svc::errno::ENOENT));
        assert_eq!(resp(s.handle(req(OP_UNREGISTER, &[h_a]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[h_a]))), Err(easy_svc::errno::ENOENT));
    }

    // Single test to avoid sharing the global TABLE between concurrent tests.
    #[test]
    fn register_resolve_list_unregister() {
        let mut s = NameSrv;
        // empty table lists 0
        assert_eq!(resp(s.handle(req(OP_LIST, &[8]))), Ok(0));
        // register requires a non-zero cap slot
        assert_eq!(resp(s.handle(req(OP_REGISTER, &[0x1111, 3, 0]))), Err(easy_svc::errno::EINVAL));
        assert_eq!(resp(s.handle(req(OP_REGISTER, &[0x1111, 3, 42]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_REGISTER, &[0x2222, 4, 43]))), Ok(1));
        // duplicate hash is rejected only when table is full; resolve finds it
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[0x1111]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[0x9999]))), Err(easy_svc::errno::ENOENT));
        // list with no Frame cap is rejected once there are entries
        assert_eq!(resp(s.handle(req(OP_LIST, &[4]))), Err(easy_svc::errno::EINVAL));
        // unregister removes the entry
        assert_eq!(resp(s.handle(req(OP_UNREGISTER, &[0x1111]))), Ok(1));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[0x1111]))), Err(easy_svc::errno::ENOENT));
        assert_eq!(resp(s.handle(req(OP_RESOLVE, &[0x2222]))), Ok(1));
        // cleanup
        assert_eq!(resp(s.handle(req(OP_UNREGISTER, &[0x2222]))), Ok(1));
        assert_eq!(resp(s.handle(req(99, &[]))), Err(easy_svc::errno::ENOSYS));
    }
}
