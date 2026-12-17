//! deleg_ud — a delegated guest that executes `ud2` (#UD, vector 6). The kernel
//! must deliver a fault event to the handler via the shared trap frame instead
//! of halting the kernel or spinning in isr_spurious.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe { core::arch::asm!("ud2", options(noreturn)) }
}
