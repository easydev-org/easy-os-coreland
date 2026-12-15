// fsver — runs as bootinit's `init` service. Reads test files via dataspace
// fs_read_all and logs len + FNV-1a, low-byte-preserving tags under 0x62.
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

fn server_main() -> ! {
    e::log(0x6101);
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s)=>s, None=>{e::log(0x6102);e::exit(1)} };
    e::log(0x6104 | (((slot as u64)&0xffff)<<16));
    let mut ctl = match e::SharedPage::map(slot, 4096) { Some(p)=>p, None=>{e::log(0x6103);e::exit(1)} };
    // FS endpoints by cap order (no numeric ids): EP#0=req, EP#1=rep.
    let fs_req = match e::find_endpoint_nth(manifest::endpoint::REQ){Some(x)=>x,None=>{e::log(0xEA01);e::exit(1)}};
    let fs_rep = match e::find_endpoint_nth(manifest::endpoint::REP){Some(x)=>x,None=>{e::log(0xEA02);e::exit(1)}};

    let files: [&[u8]; 7] = [
        b"/small.txt", b"/frag.txt", b"/direct7k.bin", b"/multi.bin", b"/big1m.bin", b"/huge.bin", b"/sparse.bin",
    ];
    let mut i = 0u64;
    while i < files.len() as u64 {
        e::log(0x6210 + i); // attempt
        match e::fs_read_all(fs_req, fs_rep, &mut ctl, files[i as usize]) {
            Some((buf, len)) => {
                let h = fnv(&buf.as_slice()[..len]);
                e::log(0x6220 + i | (((len as u64) & 0xffff) << 16));          // len lo16
                e::log(0x6230 + i | ((((len as u64) >> 16) & 0xffff) << 16));   // len hi16
                e::log(0x6240 + i | ((h & 0xffff) << 16));                      // fnv lo16
                e::log(0x6250 + i | (((h >> 16) & 0xffff) << 16));              // fnv hi16
            }
            None => { e::log(0x6260 + i); } // fail
        }
        i += 1;
    }
    e::log(0x61FF);
    e::exit(0)
}
