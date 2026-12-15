//! base_linux_fsconcw_client.rs — a REAL minixfs fs client for CONCURRENT WRITE
//! testing, natively on Linux. Two copies run at once against the SAME minixfs
//! server (each its own FsSession). Each writes its OWN file (chosen at build time
//! via --cfg cwb: client A -> /cwa.bin, client B -> /cwb.bin), reads it back,
//! verifies byte-for-byte, for ROUNDS rounds. minixfs serializes at the server but
//! the clients race on the shared reply endpoint, so a crossed/failed reply corrupts
//! a write or read -> mismatch. base-linux counterpart of fs_concw_regress.
//!
//! Success = FSCONCW_OK (0x6380); any corruption -> 0x6383.
#![no_std]
#![no_main]

use easyrt as e;

const FSCONCW_OK: u64 = 0x6380;
const FSCONCW_BAD: u64 = 0x6383;
const ROUNDS: usize = 15;

#[cfg(cwb)]
const PATH: &[u8] = b"/cwb.bin";
#[cfg(cwb)]
const SEED: u64 = 0xB2;
#[cfg(not(cwb))]
const PATH: &[u8] = b"/cwa.bin";
#[cfg(not(cwb))]
const SEED: u64 = 0xA1;

fn fnv1a(buf: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in buf {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn main() -> ! {
    let fs = match e::endpoint_named(b"fs-open") {
        Some(x) => x,
        None => { e::log(0xB301); e::exit(1) }
    };
    let sess = match e::FsSession::open(fs) {
        Some(s) => s,
        None => { e::log(0xB302); e::exit(1) }
    };
    e::log(0xB310);

    let mut buf = [0u8; 1024];
    for r in 0..ROUNDS {
        let n = 200 + (r * 7) % 800; // 200..~1000 bytes
        for i in 0..n {
            buf[i] = ((i as u64 * SEED + r as u64 * 13 + 7) & 0xff) as u8;
        }
        if !sess.write_all(PATH, &buf[..n]) {
            e::log(0xB303 | ((r as u64) << 16));
            e::exit(1);
        }
        match sess.read_all(PATH) {
            Some((rb, len)) => {
                let b = rb.as_slice();
                if len != n || fnv1a(&b[..len]) != fnv1a(&buf[..n]) {
                    e::log(FSCONCW_BAD | ((r as u64) << 16));
                    e::exit(1);
                }
            }
            None => { e::log(0xB304 | ((r as u64) << 16)); e::exit(1) }
        }
    }
    e::log(FSCONCW_OK);
    e::exit(0);
}

e::easy_entry!(main);
