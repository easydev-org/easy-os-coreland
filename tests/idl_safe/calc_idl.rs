// AUTO-GENERATED from calc.idl by easy-svc/idlgen_safe.py — do not edit.
// (module included inside a service crate or test module)

use easyrt::safe::Endpoint;

/// Wire opcode (FNV-1a 32-bit of the method name; `stop` = 0).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Op {
    Add = 993596020,
    Mul = 3951357313,
    Div = 3848448840,
    Norm = 2777358639,
    Make = 3784070831,
    Next_color = 3989228904,
    Seg_len2 = 2306072792,
    Dist2 = 3600221441,
    Stop = 0,
}
impl Op { pub fn code(self) -> u32 { self as u32 } }

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}
pub fn pack_Point(s: Point) -> u32 {
    let mut v: u32 = 0;
    v |= ((s.x as u32) & 0xFFFF) << 16;
    v |= (s.y as u32) & 0xFFFF;
    v
}
pub fn unpack_Point(v: u32) -> Point {
    let mut s = Point::default();
    s.x = ((v >> 16) & 0xFFFF) as u32 as u16;
    s.y = (v & 0xFFFF) as u32 as u16;
    s
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Seg {
    pub a: Point,
    pub b: Point,
}
pub fn pack_Seg_w(s: Seg) -> [u64; 2] {
    let mut w = [0u64; 2];
    w[0] = pack_Point(s.a) as u64;
    w[1] = pack_Point(s.b) as u64;
    w
}
pub fn unpack_Seg_w(w: &[u64]) -> Seg {
    let mut s = Seg::default();
    s.a = unpack_Point(w[0] as u32);
    s.b = unpack_Point(w[1] as u32);
    s
}

#[allow(non_camel_case_types)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Color {
    Red = 0,
    Green = 1,
    Blue = 2,
}
impl Color {
    pub fn from_u32(x: u32) -> Option<Color> {
        if x == 0 { return Some(Color::Red); }
        if x == 1 { return Some(Color::Green); }
        if x == 2 { return Some(Color::Blue); }
        None
    }
}
pub fn pack_Color(v: Color) -> u32 { v as u32 }
pub fn unpack_Color(x: u32) -> Color { Color::from_u32(x).unwrap_or(Color::Red) }

#[allow(non_camel_case_types)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Error {
    DivByZero = 1,
}

pub fn args_add(a: u16, b: u16) -> u32 {
    let mut v: u32 = 0;
    v |= ((a as u32) & 0xFFFF) << 16;
    v |= (b as u32) & 0xFFFF;
    v
}
pub fn split_add(v: u32) -> (u16, u16) {
    (((v >> 16) & 0xFFFF) as u32 as u16, (v & 0xFFFF) as u32 as u16)
}

pub fn args_mul(a: u16, b: u16) -> u32 {
    let mut v: u32 = 0;
    v |= ((a as u32) & 0xFFFF) << 16;
    v |= (b as u32) & 0xFFFF;
    v
}
pub fn split_mul(v: u32) -> (u16, u16) {
    (((v >> 16) & 0xFFFF) as u32 as u16, (v & 0xFFFF) as u32 as u16)
}

pub fn args_div(a: u16, b: u16) -> u32 {
    let mut v: u32 = 0;
    v |= ((a as u32) & 0xFFFF) << 16;
    v |= (b as u32) & 0xFFFF;
    v
}
pub fn split_div(v: u32) -> (u16, u16) {
    (((v >> 16) & 0xFFFF) as u32 as u16, (v & 0xFFFF) as u32 as u16)
}

pub fn args_norm(p: Point) -> u32 {
    let mut v: u32 = 0;
    v |= pack_Point(p) & 0xFFFFFFFF;
    v
}
pub fn split_norm(v: u32) -> (Point,) {
    (unpack_Point((v & 0xFFFFFFFF) as u32),)
}

pub fn args_make(x: u16, y: u16) -> u32 {
    let mut v: u32 = 0;
    v |= ((x as u32) & 0xFFFF) << 16;
    v |= (y as u32) & 0xFFFF;
    v
}
pub fn split_make(v: u32) -> (u16, u16) {
    (((v >> 16) & 0xFFFF) as u32 as u16, (v & 0xFFFF) as u32 as u16)
}

pub fn args_next_color(c: Color) -> u32 {
    let mut v: u32 = 0;
    v |= pack_Color(c) & 0xFFFFFFFF;
    v
}
pub fn split_next_color(v: u32) -> (Color,) {
    (unpack_Color((v & 0xFFFFFFFF) as u32),)
}

pub fn enc_seg_len2(s: Seg) -> [u64; 2] {
    let mut w = [0u64; 2];
    let t = pack_Seg_w(s);
    w[0..2].copy_from_slice(&t);
    w
}
pub fn dec_seg_len2(w: &[u64]) -> u32 {
    w[0] as u32
}

pub fn expect_seg_len2(v: u32) -> [u64; 1] {
    let mut w = [0u64; 1];
    w[0] = v as u64;
    w
}

pub fn enc_dist2(p: Point, q: Point) -> [u64; 2] {
    let mut w = [0u64; 2];
    w[0] = pack_Point(p) as u64;
    w[1] = pack_Point(q) as u64;
    w
}
pub fn dec_dist2(w: &[u64]) -> u32 {
    w[0] as u32
}

pub fn expect_dist2(v: u32) -> [u64; 1] {
    let mut w = [0u64; 1];
    w[0] = v as u64;
    w
}

/// Typed safe client for the `calc` interface over an `Endpoint`.
pub struct CalcClient {
    ep: Endpoint,
}
impl CalcClient {
    /// Wrap the interface endpoint capability granted by the manifest.
    pub fn new(ep: Endpoint) -> CalcClient { CalcClient { ep } }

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

    pub fn add(&self, a: u16, b: u16) -> u32 {
        let r = self.rpc_word(Op::Add, args_add(a, b));
        Self::decode_err(r) as u32
    }

    pub fn mul(&self, a: u16, b: u16) -> u32 {
        let r = self.rpc_word(Op::Mul, args_mul(a, b));
        Self::decode_err(r) as u32
    }

    pub fn div(&self, a: u16, b: u16) -> Result<u16, u32> {
        let r = self.rpc_word(Op::Div, args_div(a, b));
        if Self::is_err(r) { return Err(Self::errno(r)); }
        Ok(Self::decode_err(r) as u16)
    }

    pub fn norm(&self, p: Point) -> u32 {
        let r = self.rpc_word(Op::Norm, args_norm(p));
        Self::decode_err(r) as u32
    }

    pub fn make(&self, x: u16, y: u16) -> Point {
        let r = self.rpc_word(Op::Make, args_make(x, y));
        unpack_Point(Self::decode_err(r) as u32)
    }

    pub fn next_color(&self, c: Color) -> Color {
        let r = self.rpc_word(Op::Next_color, args_next_color(c));
        unpack_Color(Self::decode_err(r) as u32)
    }

    pub fn seg_len2(&self, s: Seg) -> u32 {
        let w = enc_seg_len2(s);
        let out = self.rpc_words(Op::Seg_len2, &w);
        dec_seg_len2(&out)
    }

    pub fn dist2(&self, p: Point, q: Point) -> u32 {
        let w = enc_dist2(p, q);
        let out = self.rpc_words(Op::Dist2, &w);
        dec_dist2(&out)
    }

    /// Stop the server.
    pub fn stop(&self) {
        let _ = self.ep.call(Op::Stop.code() as u64, &[]);
    }

}

