//! bigsvc — regression probe for a service ELF image larger than 2 MiB.
//!
//! The ELF carries a 20 MiB read-only data object, so its image spans 10
//! 2 MiB image frames and is larger than init's old fixed staging window. init
//! loads the segments straight into the child's image frames from the disk
//! content store (no whole-image staging copy, no 2/16 MiB cap); if either
//! limit returns, this service either fails to spawn or faults on its read.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;

#[used]
static BIG_DATA: [u8; 20 << 20] = [0x5A; 20 << 20];

fn main() -> ! {
    unsafe {
        let mut ok = 0usize;
        let p = BIG_DATA.as_ptr();
        let mut i = 0usize;
        while i < BIG_DATA.len() {
            if core::ptr::read_volatile(p.add(i)) == 0x5A { ok += 1; }
            i += 4096;
        }
        let pages = BIG_DATA.len() / 4096;
        e::console_write(b"[bigsvc] checked pages="); put_num(ok as u64);
        e::console_write(b"/"); put_num(pages as u64);
        e::console_write(b"\n");
        if ok == pages {
            e::console_write(b"[bigsvc] BIGSVC_OK\n");
        } else {
            e::console_write(b"[bigsvc] BIGSVC_FAIL\n");
            e::exit(1);
        }
    }
    loop { unsafe { e::yield_now(); } }
}

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[bigsvc] panic\nBIGSVC_FAIL\n");
    e::exit(127)
}
