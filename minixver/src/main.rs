// minixver — runs as bootinit's `init` service (fs client), reading files off the
// minixfs server via the dataspace READ_INTO path (`fs_read_all`). Logs len + FNV.
// All tags are 0x63XX so the kernel log filter (bits 8..15 == 0x63) passes them:
//   low byte = message id, bits 16+ = 16-bit data payload.
#![no_std]
#![no_main]
#![deny(unsafe_code)]
use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;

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

    let files: [&[u8]; 5] = [b"/small", b"/frag", b"/direct7k", b"/multi", b"/big"];
    let mut i = 0u64;
    while i < files.len() as u64 {
        lg(0x10 + i, 0); // attempt i
        match e::fs_read_all(FS_REQ, FS_REP, &mut ctl, files[i as usize]) {
            Some((buf, len)) => {
                let h = fnv(&buf.as_slice()[..len]);
                lg(0x20 + 2*i, (len & 0xffff) as u64);        // len lo16
                lg(0x21 + 2*i, ((len >> 16) & 0xffff) as u64); // len hi16
                lg(0x40 + 4*i + 0, (h & 0xffff));              // fnv bits 0..16
                lg(0x40 + 4*i + 1, ((h >> 16) & 0xffff));      // fnv bits 16..32
                lg(0x40 + 4*i + 2, ((h >> 32) & 0xffff));      // fnv bits 32..48
                lg(0x40 + 4*i + 3, ((h >> 48) & 0xffff));      // fnv bits 48..64
            }
            None => { lg(0xE0 + i, 0); }
        }
        i += 1;
    }
    lg(0xFF, 0);
    e::exit(0)
}
