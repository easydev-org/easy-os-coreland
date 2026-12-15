// fsconcw_worker — concurrent READ+WRITE fs client PROCESS. Two instances run
// concurrently over the SAME fs server. Each derives a UNIQUE path from its own
// tid, writes a 3000-byte pattern repeatedly (fs_write_all), then reads it back
// and verifies byte-for-byte. A crossed reply corrupts a write/read; a write
// isolation bug lets the other worker's data bleed in. Success: WOK (0x6370)
// exit 0; failure: WBAD (0x6371) exit 1.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6372); // W_UP
    // The parent grants our fs endpoints right after spawn(); spin until present.
    let mut tries = 0u64;
    let req = loop {
        if let Some(x) = e::find_endpoint_nth(manifest::endpoint::REQ) { break x; }
        e::yield_now(); tries += 1;
        if tries > 5_000_000 { e::log(0x6373); e::exit(1); }
    };
    let rep = match e::find_endpoint_nth(manifest::endpoint::REP){Some(x)=>x,None=>{e::log(0x6374);e::exit(1)}};
    let mut ctl = match e::SharedPage::map(e::find_cap_nth(e::CAP_SHAREDPAGE, 0).unwrap_or(0), 4096) {
        Some(p)=>p, None=>{e::log(0x6375);e::exit(1)}
    };

    // Unique path from our tid: /wNN.bin
    let tid = (e::self_tid() & 0x7f) as u8;
    let d1 = b'0' + ((tid / 10) % 10);
    let d2 = b'0' + (tid % 10);
    let pathbuf: [u8; 9] = [b'/', b'w', d1, d2, b'.', b'b', b'i', b'n', 0];
    let path = &pathbuf[..8];

    let mut buf = [0u8; 3000];
    let mut k = 0usize;
    while k < buf.len() { buf[k] = (k as u8).wrapping_mul(7).wrapping_add(tid.wrapping_mul(33)); k += 1; }

    let mut round = 0u64;
    let mut ok = 0u64;
    let mut bad = 0u64;
    while round < 15 {
        if !e::fs_write_all(req, rep, &mut ctl, path, &buf) { bad += 1; }
        match e::fs_read_all(req, rep, &mut ctl, path) {
            Some((got, len)) => {
                if len == buf.len() && got.as_slice()[..len] == buf[..] { ok += 1; } else { bad += 1; }
            }
            None => { bad += 1; }
        }
        round += 1;
    }
    e::log(0x6376 | ((ok & 0xffff) << 16));
    e::log(0x6377 | ((bad & 0xffff) << 16));
    if bad == 0 && ok > 0 { e::log(0x6370); e::exit(0) } else { e::log(0x6371); e::exit(1) }
}
