//! sleepy — a minimal long-running service used by the zone dynamic-spawn test:
//! logs 0x63C0 and sleeps forever (stays alive until killed by the zone manager).
#![no_std]
#![no_main]
use easyrt as e;
fn main() -> ! {
    e::log(0x63C0);
    loop { e::sleep(100); }
}
e::easy_entry!(main);
