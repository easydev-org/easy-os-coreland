//! hello_rs — a minimal Rust user program using easyrt (safe API only above the
//! entry shim). Proves Rust `no_std` user programs build and load on easyos.
#![no_std]
#![no_main]
#![deny(unsafe_code)] // enforced: no unsafe in this server (entry-point no_mangle excepted)

use easyrt as e;

/// Entry shim: the kernel jumps here with a normal (SysV) stack. Set up nothing
/// special; call `main`. Marked `#[no_mangle]` so it is the ELF entry.
#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::console_write(b"[rust-server] hello from a safe Rust user program\n");
    e::log(0xA0_0001); // RUST_USER_OK
    e::exit(0);
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
