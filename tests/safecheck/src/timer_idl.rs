#![allow(dead_code, non_camel_case_types)]
// AUTO-GENERATED from timer.idl by easy-svc/idlgen_safe.py — do not edit.
// (module included inside a service crate or test module)

use easyrt::safe::Endpoint;

/// Wire opcode (FNV-1a 32-bit of the method name; `stop` = 0).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Op {
    Now_ns = 1,
    Now_ms = 2,
    Sleep_ms = 3,
    Hz = 4,
    Stop = 0,
}
impl Op { pub fn code(self) -> u32 { self as u32 } }

pub fn args_now_ns() -> u32 {
    let v: u32 = 0;
    v
}
pub fn split_now_ns(_v: u32) -> () {
    ()
}

pub fn args_now_ms() -> u32 {
    let v: u32 = 0;
    v
}
pub fn split_now_ms(_v: u32) -> () {
    ()
}

pub fn args_sleep_ms(ms: u32) -> u32 {
    let mut v: u32 = 0;
    v |= (ms as u32) & 0xFFFFFFFF;
    v
}
pub fn split_sleep_ms(v: u32) -> (u32,) {
    ((v & 0xFFFFFFFF) as u32 as u32,)
}

pub fn args_hz() -> u32 {
    let v: u32 = 0;
    v
}
pub fn split_hz(_v: u32) -> () {
    ()
}

/// Typed safe client for the `timer` interface over an `Endpoint`.
pub struct TimerClient {
    ep: Endpoint,
}
impl TimerClient {
    /// Wrap the interface endpoint capability granted by the manifest.
    pub fn new(ep: Endpoint) -> TimerClient { TimerClient { ep } }

    /// Call a narrow method: one packed argument word, one reply word.
    fn rpc_word(&self, op: Op, arg: u32) -> u64 {
        let m = self.ep.call(op.code() as u64, &[arg as u64]);
        m.word(0)
    }

    /// Call a wide method: one word per field, reply words decoded in order.
    fn rpc_words(&self, op: Op, words: &[u64]) -> [u64; 16] {
        let m = self.ep.call(op.code() as u64, words);
        let mut out = [0u64; 16];
        let n = if m.len > 16 { 16 } else { m.len };
        for i in 0..n { out[i] = m.word(i); }
        out
    }

    /// Decode a narrow session reply (bit 63 = error, low 32 bits = errno).
    fn decode_err(word: u64) -> u64 { word & 0x7fff_ffff_ffff_ffff }

    fn is_err(word: u64) -> bool { word >> 63 != 0 }

    fn errno(word: u64) -> u32 { (word & 0xffff_ffff) as u32 }

    pub fn now_ns(&self) -> u64 {
        let r = self.rpc_word(Op::Now_ns, args_now_ns());
        Self::decode_err(r) as u64
    }

    pub fn now_ms(&self) -> u64 {
        let r = self.rpc_word(Op::Now_ms, args_now_ms());
        Self::decode_err(r) as u64
    }

    pub fn sleep_ms(&self, ms: u32) -> u32 {
        let r = self.rpc_word(Op::Sleep_ms, args_sleep_ms(ms));
        Self::decode_err(r) as u32
    }

    pub fn hz(&self) -> u32 {
        let r = self.rpc_word(Op::Hz, args_hz());
        Self::decode_err(r) as u32
    }

    /// Stop the server.
    pub fn stop(&self) {
        let _ = self.ep.call(Op::Stop.code() as u64, &[]);
    }

}

