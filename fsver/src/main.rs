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
    // Open a per-client fs SESSION on the fs server's OPEN endpoint (EP#0).
    let fs_open = match e::find_endpoint_nth(manifest::endpoint::REQ){Some(x)=>x,None=>{e::log(0xEA01);e::exit(1)}};
    let sess = match e::FsSession::open(fs_open) { Some(s)=>s, None=>{e::log(0xEA02);e::exit(1)} };

    let files: [&[u8]; 7] = [
        b"/small.txt", b"/frag.txt", b"/direct7k.bin", b"/multi.bin", b"/big1m.bin", b"/huge.bin", b"/sparse.bin",
    ];
    let mut i = 0u64;
    while i < files.len() as u64 {
        e::log(0x6210 + i); // attempt
        let __r = sess.read_all(files[i as usize]);
        match __r {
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
