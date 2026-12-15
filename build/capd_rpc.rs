// AUTO-GENERATED from capd.idl by idlgen — do not edit.
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Op {
    Ping = 375255177,
    Getcap = 520762837,
    Usecap = 1881217316,
    Stop = 0,
}
impl Op { pub fn code(self) -> u32 { self as u32 } }

/// A capability slot handle transferred over RPC.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct CapSlot(pub u64);
pub fn args_ping(x: u16) -> u32 {
    let mut v: u32 = 0;
    v |= (x as u32) & 0xFFFF;
    v
}
pub fn split_ping(v: u32) -> (u16,) {
    ((v & 0xFFFF) as u32 as u16,)
}

pub fn enc_getcap(id: u8) -> [u64; 1] {
    let mut w = [0u64; 1];
    w[0] = id as u64;
    w
}

pub fn enc_usecap(c: CapSlot, x: u16) -> [u64; 1] {
    let mut w = [0u64; 1];
    w[0] = x as u64;
    w
}
pub fn dec_usecap(w: &[u64]) -> u32 {
    w[0] as u32
}

pub fn write_val_u32(v: u32, out: &mut [u64]) -> usize {
    out[0] = v as u64;
    1
}

pub trait Client {
    fn rpc(&self, op: u32, arg: u32) -> u64;
    fn rpc_v(&self, op: u32, in_words: &[u64], out: &mut [u64]) -> usize;
    fn rpc_v_caps(&self, op: u32, in_words: &[u64], in_caps: &[usize], out: &mut [u64], out_caps: &mut [usize]) -> usize;
    /// Call a method passing a shared buffer BY CAPABILITY (zero-copy). The
    /// buffer cap is attached as the input capability and its length appended
    /// as the last word; the server maps the SAME pages. Default impl over
    /// rpc_v_caps so it works with any Session-like transport.
    fn call_buffer(&self, op: u32, words: &[u64], buf: &::easyrt::SharedBuffer) -> u64 {
        let mut inw = [0u64; ::easyrt::MSG_WORDS - 1];
        let mut n = 0usize;
        for &w in words.iter().take(::easyrt::MSG_WORDS - 2) { inw[n] = w; n += 1; }
        inw[n] = buf.len() as u64; n += 1;
        let mut out = [0u64; 1];
        let _ = self.rpc_v_caps(op, &inw[..n], &[buf.cap_slot()], &mut out, &mut []);
        out[0]
    }
    fn ping(&self, x: u16) -> u32 {
        let reply = self.rpc(Op::Ping.code(), args_ping(x));
        reply as u32
    }
    fn getcap(&self, id: u8) -> CapSlot {
        let inw = enc_getcap(id);
        let mut out = [0u64; ::easyrt::MSG_WORDS];
        let mut oc = [0usize; 1];
        let _n = self.rpc_v_caps(Op::Getcap.code(), &inw, &[], &mut out, &mut oc);
        if oc[0] != 0 { CapSlot(oc[0] as u64) } else { CapSlot(u64::MAX) }
    }
    fn usecap(&self, c: CapSlot, x: u16) -> u32 {
        let inw = enc_usecap(c, x);
        let mut out = [0u64; ::easyrt::MSG_WORDS];
        let in_caps = [c.0 as usize];
        let mut oc = [0usize; 1];
        let _n = self.rpc_v_caps(Op::Usecap.code(), &inw, &in_caps, &mut out, &mut oc);
        dec_usecap(&out[.._n])
    }
    fn stop(&self) { let _ = self.rpc(Op::Stop.code(), 0); }
}

pub trait Server {
    fn ping(&mut self, x: u16) -> u32;
    fn getcap(&mut self, id: u8) -> CapSlot;
    fn usecap(&mut self, c: CapSlot, x: u16) -> u32;
    fn stop(&mut self) {}
}

/// Dispatch a single-word request (narrow methods); None = stop.
pub fn dispatch<S: Server>(srv: &mut S, op: u32, arg: u32) -> Option<u64> {
    match op {
        375255177 => { let t = split_ping(arg); Some((srv.ping(t.0) as u64)) },
        0 => { srv.stop(); None },
        _ => Some(::easyrt::reply_err(255)),
    }
}

/// Dispatch a multi-word request (wide methods); writes reply words into out,
/// returns Some(out_len) or None to stop. in_words excludes the opcode.
pub fn dispatch_v<S: Server>(srv: &mut S, op: u32, inw: &[u64], out: &mut [u64]) -> Option<usize> {
    match op {
        _ => { let _ = (srv, inw, out); Some(0) }
    }
}

/// Dispatch a capability-bearing request. `in_cap` is the input capability
/// slot delivered with the request (-1 if none). Returns Some((reply_word_len,
/// out_cap_slot_or_-1)). Input words (inw) exclude the opcode and any caps.
pub fn dispatch_cap<S: Server>(srv: &mut S, op: u32, inw: &[u64], out: &mut [u64], in_cap: i64) -> Option<(usize, i64)> {
    match op {
        520762837 => {
            let id = inw[0] as u8;
            let v = srv.getcap(id);
            let _ = out;
            Some((0usize, if v.0 == u64::MAX { -1 } else { v.0 as i64 }))
        }
        1881217316 => {
            let c = CapSlot(in_cap as u64);
            let x = inw[0] as u16;
            let v = srv.usecap(c, x);
            Some((write_val_u32(v, out), -1))
        }
        _ => None, // not a capability-bearing method
    }
}

