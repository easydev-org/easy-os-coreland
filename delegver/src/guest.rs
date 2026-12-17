//! deleg_guest — a delegated "Unix guest": every `int $0x80` from this task is
//! intercepted by the kernel and handed to the supervisor (never executed as an
//! easyos syscall). It therefore uses NO easyrt wrappers at all — only the raw
//! trap instruction.
//!
//! It issues three delegated calls (nr 0x11/0x12/0x13) and checks that the
//! supervisor's return values arrive in %rax (issue #6: open→read→write chain
//! must see the supervisor's return, and back-to-back calls must not re-execute
//! or skip instructions). It then makes a final call nr=0xE0 with the three
//! observed values in rdi/rsi/rdx so the supervisor can read them via
//! SUP_GETREGS (also proving #4's register-frame access).
#![no_std]
#![no_main]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[inline(always)]
unsafe fn trap(nr: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let r: u64;
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "int $0x80",
        inlateout("rax") nr => r,
        in("rdi") a0, in("rsi") a1, in("rdx") a2,
        lateout("rcx") _, lateout("r11") _,
        options(nostack),
    );
    #[cfg(target_arch = "aarch64")]
    core::arch::asm!(
        "svc #0",
        in("x8") nr, inout("x0") a0 => r, in("x1") a1, in("x2") a2,
        options(nostack),
    );
    #[cfg(target_arch = "riscv64")]
    core::arch::asm!(
        "ecall",
        in("a7") nr, inout("a0") a0 => r, in("a1") a1, in("a2") a2,
        options(nostack),
    );
    r
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        let r1 = trap(0x11, 0x101, 0, 0);
        let r2 = trap(0x12, 0x202, 0, 0);
        let r3 = trap(0x13, 0x303, 0, 0);
        // Final call carries the observed returns in the arg registers.
        let _ = trap(0xE0, r1, r2, r3);
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
