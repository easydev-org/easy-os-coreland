#![no_std]
#![no_main]

use easyrt as e;

fn main() -> ! { named::run() }

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[named] panic\n");
    e::exit(127)
}
