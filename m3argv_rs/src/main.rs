//! m3argv_rs — child used to prove the STARTUP CHANNEL delivers argv.
//! Reads argv[0..] from STARTUP_VA (see libeasyrt startup_* helpers) and logs
//! a checkable tag: M3_ARGV(0xDE30) if argv[0] == "hello-argv", else M3_BAD.
#![no_std]
#![no_main]
#![deny(unsafe_code)] // enforced: no unsafe in this server (entry-point no_mangle excepted)

use libeasyrt as e;

const OK: u64 = 0xDE30;
const BAD: u64 = 0xDE3F;

#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! {
    if !e::has_startup() {
        e::log(BAD | (1 << 16));
        e::exit(1);
    }
    let mut buf = [0u8; 64];
    let n = e::startup_argv(0, &mut buf);
    let want = b"hello-argv";
    if n >= want.len() && &buf[..want.len()] == want {
        e::log(OK);
        e::exit(0);
    } else {
        // log how many bytes + first byte for diagnosis
        e::log(BAD | ((n as u64 & 0xffff) << 16));
        e::exit(1);
    }
}
