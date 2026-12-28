//! dynchild — marked child for the OP_SPAWN startup-strings regression (#15).
//! Prints DYNCHILD_STARTUP_OK only when argv[1] == "dyn-marker" and env
//! contains "DYNCHILD=1".
#![no_std]
#![no_main]
#![allow(unsafe_code)]
mod service;

use easyrt as e;
use easy_svc::startup;
fn eq(a: &[u8], b: &[u8]) -> bool { a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y) }
fn main() -> ! {
    let mut a1 = [0u8; 32];
    let n1 = startup::argv(1, &mut a1);
    let mut env = [0u8; 32];
    let ne = startup::env(0, &mut env);
    if eq(&a1[..n1], b"dyn-marker") && eq(&env[..ne], b"DYNCHILD=1") {
        e::console_write(b"DYNCHILD_STARTUP_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}
e::easy_entry!(main);
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { e::exit(127) }
