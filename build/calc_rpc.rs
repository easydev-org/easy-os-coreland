// AUTO-GENERATED from calc.idl by idlgen — do not edit.
pub const VERSION: u32 = 1;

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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Op {
    Add = 993596020,
    Mul = 3951357313,
    Div = 3848448840,
    Norm = 2777358639,
    Make = 3784070831,
    Next_color = 3989228904,
    Count_bytes = 4076013416,
    Seg_len2 = 2306072792,
    Dist2 = 3600221441,
    Stop = 0,
}
impl Op { pub fn code(self) -> u32 { self as u32 } }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Error {
    DivByZero = 1,
}

/// A capability slot handle transferred over RPC.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct CapSlot(pub u64);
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

pub fn enc_dist2(p: Point, q: Point) -> [u64; 2] {
    let mut w = [0u64; 2];
    w[0] = pack_Point(p) as u64;
    w[1] = pack_Point(q) as u64;
    w
}
pub fn dec_dist2(w: &[u64]) -> u32 {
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
    fn add(&self, a: u16, b: u16) -> u32 {
        let reply = self.rpc(Op::Add.code(), args_add(a, b));
        reply as u32
    }
    fn mul(&self, a: u16, b: u16) -> u32 {
        let reply = self.rpc(Op::Mul.code(), args_mul(a, b));
        reply as u32
    }
    fn div(&self, a: u16, b: u16) -> Result<u16, Error> {
        let reply = self.rpc(Op::Div.code(), args_div(a, b));
        #[allow(unreachable_patterns)]
        match ::easyrt::reply_status(reply) {
            0 => Ok(::easyrt::reply_value(reply) as u16),
            1 => Err(Error::DivByZero),
            _ => Err(Error::DivByZero),
        }
    }
    fn norm(&self, p: Point) -> u32 {
        let reply = self.rpc(Op::Norm.code(), args_norm(p));
        reply as u32
    }
    fn make(&self, x: u16, y: u16) -> Point {
        let reply = self.rpc(Op::Make.code(), args_make(x, y));
        unpack_Point(reply as u32)
    }
    fn next_color(&self, c: Color) -> Color {
        let reply = self.rpc(Op::Next_color.code(), args_next_color(c));
        unpack_Color(reply as u32)
    }
    fn count_bytes(&self, data: &[u8]) -> u32 {
        let mut words = [0u64; ::easyrt::MSG_WORDS - 2];
        words[0] = data.len() as u64;
        let mut __sb = match ::easyrt::SharedBuffer::create(if data.is_empty() { 1 } else { data.len() }) { Some(b) => b, None => return Default::default() };
        __sb.as_mut_slice()[..data.len()].copy_from_slice(data);
        let reply = self.call_buffer(Op::Count_bytes.code(), &words[..1], &__sb);
        reply as u32
    }
    fn seg_len2(&self, s: Seg) -> u32 {
        let inw = enc_seg_len2(s);
        let mut out = [0u64; ::easyrt::MSG_WORDS];
        let n = self.rpc_v(Op::Seg_len2.code(), &inw, &mut out);
        if n == 0 { return Default::default(); }
        dec_seg_len2(&out[..n])
    }
    fn dist2(&self, p: Point, q: Point) -> u32 {
        let inw = enc_dist2(p, q);
        let mut out = [0u64; ::easyrt::MSG_WORDS];
        let n = self.rpc_v(Op::Dist2.code(), &inw, &mut out);
        if n == 0 { return Default::default(); }
        dec_dist2(&out[..n])
    }
    fn stop(&self) { let _ = self.rpc(Op::Stop.code(), 0); }
}

pub trait Server {
    fn add(&mut self, a: u16, b: u16) -> u32;
    fn mul(&mut self, a: u16, b: u16) -> u32;
    fn div(&mut self, a: u16, b: u16) -> Result<u16, Error>;
    fn norm(&mut self, p: Point) -> u32;
    fn make(&mut self, x: u16, y: u16) -> Point;
    fn next_color(&mut self, c: Color) -> Color;
    fn count_bytes(&mut self, data: &[u8]) -> u32;
    fn seg_len2(&mut self, s: Seg) -> u32;
    fn dist2(&mut self, p: Point, q: Point) -> u32;
    fn stop(&mut self) {}
}

/// Dispatch a single-word request (narrow methods); None = stop.
pub fn dispatch<S: Server>(srv: &mut S, op: u32, arg: u32) -> Option<u64> {
    match op {
        993596020 => { let t = split_add(arg); Some((srv.add(t.0, t.1) as u64)) },
        3951357313 => { let t = split_mul(arg); Some((srv.mul(t.0, t.1) as u64)) },
        3848448840 => { let t = split_div(arg); let r = srv.div(t.0, t.1); Some(match r { Ok(v) => ::easyrt::reply_ok((v as u64)), Err(e) => ::easyrt::reply_err(e as u8) }) },
        2777358639 => { let t = split_norm(arg); Some((srv.norm(t.0) as u64)) },
        3784070831 => { let t = split_make(arg); Some(pack_Point(srv.make(t.0, t.1)) as u64) },
        3989228904 => { let t = split_next_color(arg); Some(pack_Color(srv.next_color(t.0)) as u64) },
        0 => { srv.stop(); None },
        _ => Some(::easyrt::reply_err(255)),
    }
}

/// Dispatch a multi-word request (wide methods); writes reply words into out,
/// returns Some(out_len) or None to stop. in_words excludes the opcode.
pub fn dispatch_v<S: Server>(srv: &mut S, op: u32, inw: &[u64], out: &mut [u64]) -> Option<usize> {
    match op {
        2306072792 => {
            let s = unpack_Seg_w(&inw[0..2]);
            let v = srv.seg_len2(s);
            Some(write_val_u32(v, out))
        }
        3600221441 => {
            let p = unpack_Point(inw[0] as u32);
            let q = unpack_Point(inw[1] as u32);
            let v = srv.dist2(p, q);
            Some(write_val_u32(v, out))
        }
        _ => Some(0),
    }
}

/// Dispatch a request carrying a `region`/`buffer` shared-buffer capability.
/// `inw` is the request words (opcode excluded), exactly as the client sent
/// them. call_buffer always appends the SharedBuffer length as the LAST word,
/// so the buffer is mapped to exactly that size (no over-read). For a
/// `buffer` param the client also supplies its logical byte length in the
/// word just before (so an empty buffer round-trips). `in_cap` is the
/// delivered cap slot (-1 if none). Returns Some(reply_word) or None.
pub fn dispatch_region<S: Server>(srv: &mut S, op: u32, inw: &[u64], in_cap: i64) -> Option<u64> {
    let _ = in_cap;
    if inw.is_empty() { return None; }
    let __buflen = inw[inw.len() - 1] as usize;
    let __sh = ::easyrt::recv_buffer(__buflen)?;
    match op {
        4076013416 => {
            let __base = 0usize;
            let __n_data = inw[inw.len() - 2] as usize;
            let data = &__sh.as_slice()[..__n_data.min(__sh.len())];
            Some(srv.count_bytes(data) as u64)
        }
        _ => None,
    }
}

