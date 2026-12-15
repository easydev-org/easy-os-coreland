// fsconc_worker — a concurrent fs client PROCESS. fsconcver cap-copies the fs
// req (EP#0) + rep (EP#1) endpoints and a control SharedPage (#0) to it. The
// worker reads every test file many times and, for each read, IMMEDIATELY
// re-reads it and requires byte-identical FNV + length. A reply crossed with the
// OTHER concurrent worker would yield a different buffer/size and fail. Success:
// WORKER_OK (0x6360), exit 0. Any mismatch: WORKER_BAD (0x6361), exit 1.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

const N: usize = 6;
static FILES: [&[u8]; N] = [
    b"/small.txt", b"/frag.txt", b"/direct7k.bin", b"/multi.bin", b"/big1m.bin", b"/huge.bin",
];

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for &b in bytes { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    h
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6362); // WORKER_UP
    // The parent grants our fs endpoints right after spawn(); spin briefly until
    // the caps appear (avoids the spawn-before-grant race).
    let mut tries = 0u64;
    let req = loop {
        if let Some(x) = e::find_endpoint_nth(manifest::endpoint::REQ) { break x; }
        e::yield_now(); tries += 1;
        if tries > 5_000_000 { e::log(0x6363); e::exit(1); }
    };
    let rep = match e::find_endpoint_nth(manifest::endpoint::REP){Some(x)=>x,None=>{e::log(0x6364);e::exit(1)}};
    let mut ctl = match e::SharedPage::map(e::find_cap_nth(e::CAP_SHAREDPAGE, 0).unwrap_or(0), 4096) {
        Some(p)=>p, None=>{e::log(0x6365);e::exit(1)}
    };
    let mut r = 0u64;
    let mut ok = 0u64;
    let mut bad = 0u64;
    while r < 20 {
        let mut i = 0usize;
        while i < N {
            match e::fs_read_all(req, rep, &mut ctl, FILES[i]) {
                Some((b1, l1)) => {
                    let h1 = fnv(&b1.as_slice()[..l1]);
                    match e::fs_read_all(req, rep, &mut ctl, FILES[i]) {
                        Some((b2, l2)) => {
                            let h2 = fnv(&b2.as_slice()[..l2]);
                            if l1 == l2 && h1 == h2 { ok += 1; } else { bad += 1; }
                        }
                        None => { bad += 1; }
                    }
                }
                None => { bad += 1; }
            }
            i += 1;
        }
        r += 1;
    }
    e::log(0x6367 | ((ok & 0xffff) << 16));
    e::log(0x6368 | ((bad & 0xffff) << 16));
    if bad == 0 && ok > 0 {
        e::log(0x6360); // WORKER_OK
        e::exit(0)
    } else {
        e::log(0x6361); // WORKER_BAD
        e::exit(1)
    }
}
