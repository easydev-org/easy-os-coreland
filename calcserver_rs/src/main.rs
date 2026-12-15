//! Calc service (ring 3, safe Rust) using IDL-generated RPC (see idl/calc.idl).
//! The whole wire interface (opcodes, codecs, traits, dispatch) is generated from
//! the one IDL definition and included here; the server only implements the typed
//! handlers in the generated `Server` trait.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use libeasyrt as e;

// Shared interface generated from idl/calc.idl (client includes the same file).
mod calc_rpc {
    include!("../../build/calc_rpc.rs");
}

// Endpoints are discovered by capability order (no numeric ids): the launcher
// grants EP#0 (request, RECV) and EP#1 (reply, SEND) as Endpoint objects.
#[inline] fn req_ep() -> u64 { e::find_endpoint_nth(manifest::endpoint::REQ).unwrap_or(u64::MAX) }
#[inline] fn rep_ep() -> u64 { e::find_endpoint_nth(manifest::endpoint::REP).unwrap_or(u64::MAX) }

struct Calc;
impl calc_rpc::Server for Calc {
    fn add(&mut self, a: u16, b: u16) -> u32 {
        a as u32 + b as u32
    }
    fn mul(&mut self, a: u16, b: u16) -> u32 {
        a as u32 * b as u32
    }
    fn div(&mut self, a: u16, b: u16) -> Result<u16, calc_rpc::Error> {
        if b == 0 {
            Err(calc_rpc::Error::DivByZero)
        } else {
            Ok(a / b)
        }
    }
    fn norm(&mut self, p: calc_rpc::Point) -> u32 {
        p.x as u32 * p.x as u32 + p.y as u32 * p.y as u32
    }
    fn make(&mut self, x: u16, y: u16) -> calc_rpc::Point {
        calc_rpc::Point { x, y }
    }
    fn seg_len2(&mut self, s: calc_rpc::Seg) -> u32 {
        let dx = s.b.x as i32 - s.a.x as i32;
        let dy = s.b.y as i32 - s.a.y as i32;
        (dx * dx + dy * dy) as u32
    }
    fn count_bytes(&mut self, data: &[u8]) -> u32 {
        data.len() as u32
    }
    fn next_color(&mut self, c: calc_rpc::Color) -> calc_rpc::Color {
        match c {
            calc_rpc::Color::Red => calc_rpc::Color::Green,
            calc_rpc::Color::Green => calc_rpc::Color::Blue,
            calc_rpc::Color::Blue => calc_rpc::Color::Red,
        }
    }
    fn dist2(&mut self, p: calc_rpc::Point, q: calc_rpc::Point) -> u32 {
        let dx = p.x as i32 - q.x as i32; let dy = p.y as i32 - q.y as i32;
        (dx*dx + dy*dy) as u32
    }
}

#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
#[allow(unsafe_code)]
pub extern "C" fn _start() -> ! {
    e::log(0x9700); // CALC_UP
    let svc = core::cell::RefCell::new(Calc);
    // Modern IDL transport: `buffer`/`region` params arrive as a shared-buffer
    // capability (zero-copy), not inline words. serve_caps hands us the cap slot;
    // we route a buffer-bearing op to dispatch_region, everything multi-word to
    // dispatch_v, and single-word ops through the narrow `dispatch`.
    e::serve_caps(req_ep(), rep_ep(),
        |op, arg| calc_rpc::dispatch(&mut *svc.borrow_mut(), op, arg),
        |op, inw, out, incap| {
            if let Some(rep) = calc_rpc::dispatch_region(&mut *svc.borrow_mut(), op, inw, incap) {
                out[0] = rep;
                return Some((1usize, -1));
            }
            calc_rpc::dispatch_v(&mut *svc.borrow_mut(), op, inw, out).map(|n| (n, -1))
        })
}