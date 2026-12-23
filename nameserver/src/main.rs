#![no_std]
#![no_main]

use easyrt as e;

fn main() -> ! { nameserver::run() }

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[nameserver] panic\n");
    e::exit(127)
}
