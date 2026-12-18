//! deleg_xm — a delegated guest that unmasks an SSE floating-point exception
//! (MXCSR.IM=0) and executes a signalling SSE op (`divss 0/0`), raising #XM
//! (vector 19). Issue #13: the kernel must deliver TF_EVENT_FAULT to the handler
//! (shared trap frame) instead of halting the machine.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        // MXCSR: all masks except invalid operation (bit 7 IM=0), default exceptions.
        let csr: u32 = 0x1f00;
        // 0.0 / 0.0 with IM unmasked -> #XM on divss.
        let a: f32 = 0.0;
        let b: f32 = 0.0;
        let mut r: f32 = 0.0;
        core::arch::asm!(
            "ldmxcsr [{csr}]",
            "movss xmm0, [{a}]",
            "divss xmm0, [{b}]",
            "movss [{r}], xmm0",
            csr = in(reg) &csr,
            a = in(reg) &a,
            b = in(reg) &b,
            r = in(reg) &mut r,
            out("xmm0") _,
            options(nostack),
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
