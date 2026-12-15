// minixver — fs client test for the minixfs server. Two phases:
//   A) READ: read the pre-populated files via fs_read_all (dataspace READ_INTO).
//   B) WRITE: write a known-pattern file via fs_write_all (dataspace WRITE_FROM),
//      then read it back and verify — exercising the REAL guest write path over
//      the blk driver (which the read-only regressions never covered).
// All tags are 0x63XX so the kernel log filter passes them.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

// FS endpoints by cap order (no numeric ids).


#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! { server_main() }

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 1469598103934665603;
    for &b in bytes { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    h
}

#[inline]
fn lg(msg: u64, data: u64) { e::log(0x6300 | (msg & 0xff) | ((data & 0xffff) << 16)); }

fn server_main() -> ! {
    e::log(0x6301);
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s)=>s, None=>{e::log(0x6302);e::exit(1)} };
    let mut ctl = match e::SharedPage::map(slot, 4096) { Some(p)=>p, None=>{e::log(0x6303);e::exit(1)} };
    let fs_req = match e::find_endpoint_nth(manifest::endpoint::REQ){Some(x)=>x,None=>{e::log(0xEA01);e::exit(1)}};
    let fs_rep = match e::find_endpoint_nth(manifest::endpoint::REP){Some(x)=>x,None=>{e::log(0xEA02);e::exit(1)}};

    // ---- Phase A: read the pre-populated files ----
    let files: [&[u8]; 5] = [b"/small", b"/frag", b"/direct7k", b"/multi", b"/big"];
    let mut i = 0u64;
    while i < files.len() as u64 {
        lg(0x10 + i, 0);
        match e::fs_read_all(fs_req, fs_rep, &mut ctl, files[i as usize]) {
            Some((buf, len)) => {
                let h = fnv(&buf.as_slice()[..len]);
                lg(0x20 + 2*i, (len & 0xffff) as u64);
                lg(0x21 + 2*i, ((len >> 16) & 0xffff) as u64);
                lg(0x40 + 4*i + 0, (h & 0xffff));
                lg(0x40 + 4*i + 1, ((h >> 16) & 0xffff));
                lg(0x40 + 4*i + 2, ((h >> 32) & 0xffff));
                lg(0x40 + 4*i + 3, ((h >> 48) & 0xffff));
            }
            None => { lg(0xE0 + i, 0); }
        }
        i += 1;
    }

    // ---- Phase B: WRITE a 5000-byte /wtest, then read it back and verify ----
    const WN: usize = 5000;
    let mut wbuf = match e::SharedBuffer::create(WN) { Some(b)=>b, None=>{lg(0x80,0); e::exit(1)} };
    { let s = wbuf.as_mut_slice(); for k in 0..WN { s[k] = (k*7+3) as u8; } }
    let wh = fnv(&wbuf.as_slice()[..WN]);
    lg(0x81, 0); // write attempt
    if e::fs_write_all(fs_req, fs_rep, &mut ctl, b"/wtest", &wbuf.as_slice()[..WN]) {
        lg(0x82, (wh & 0xffff)); // wrote, hash lo16
        lg(0x83, ((wh >> 16) & 0xffff));
    } else {
        lg(0x84, 0); // write FAILED
        e::exit(1);
    }
    // read back /wtest and compare hash
    match e::fs_read_all(fs_req, fs_rep, &mut ctl, b"/wtest") {
        Some((rb, rl)) => {
            let rh = fnv(&rb.as_slice()[..rl]);
            lg(0x85, (rl & 0xffff) as u64);
            lg(0x86, (rh & 0xffff));
            lg(0x87, ((rh >> 16) & 0xffff));
            lg(0x88, ((rh >> 32) & 0xffff));
            lg(0x89, ((rh >> 48) & 0xffff));
        }
        None => { lg(0x8A, 0); } // readback FAILED
    }
    lg(0xFF, 0);
    e::exit(0)
}
