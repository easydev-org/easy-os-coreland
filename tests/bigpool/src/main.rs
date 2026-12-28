//! bigpool — issue #11 regression probe: a service declaring a 128 MiB RAM
//! untyped (CAP_UNTYPED(27)) must spawn: declared untypeds are carved from
//! init's boot untyped, not folded into the (128 MiB capped) service arena.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::startup;

fn fail() -> ! { e::console_write(b"[bigpool] FAIL\nBIGPOOL_FAIL\n"); e::exit(1) }

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        if ep == 0 || rep == 0 { fail(); }
        let pool = startup::cap_slot(2).unwrap_or(0);
        if pool == 0 || e::debug_cap_identify(pool) != 2 { fail(); }
        #[cfg(target_arch = "x86_64")] let fty = e::OT_X86_4K;
        #[cfg(target_arch = "aarch64")] let fty = e::OT_ARM_SMALL_PAGE;
        #[cfg(target_arch = "riscv64")] let fty = e::OT_RISCV_4K_PAGE;
        if e::untyped_retype(pool, fty, 12, e::SELF_CNODE, 0, 0, 200, 1).is_err() { fail(); }
        e::console_write(b"[bigpool] 128 MiB pool untyped usable\nBIGPOOL_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[bigpool] panic\nBIGPOOL_FAIL\n");
    e::exit(127)
}
