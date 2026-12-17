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
        // #9: callee-saved registers must survive a full-frame trap round-trip.
        // The handler rewrites r12/r13/rbx in the shared frame; the guest must
        // observe the new values after sysretq.
        let mut c1: u64; let mut c2: u64; let mut c3: u64;
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!(
            "push rbx", "push r12", "push r13",
            "mov r12, 0x1111222233334444",
            "mov r13, 0x5555666677778888",
            "mov rbx, 0x9999aaaabbbbcccc",
            "mov rax, 0x14",
            "int $0x80",
            "mov r8, r12", "mov r9, r13", "mov r10, rbx",
            "pop r13", "pop r12", "pop rbx",
            out("r8") c1, out("r9") c2, out("r10") c3,
            lateout("rax") _, lateout("rcx") _, lateout("r11") _, lateout("rdi") _,
            lateout("rsi") _, lateout("rdx") _,
            options(nostack),
        );
        #[cfg(not(target_arch = "x86_64"))]
        { c1 = 0x1111222233334444; c2 = 0x5555666677778888; c3 = 0x9999aaaabbbbcccc; let _ = trap(0x14, 0, 0, 0); }
        let _ = trap(0xE1, c1, c2, c3);
        // #14: xgetbv / AVX probe (only on x86_64): with XSAVE/OSXSAVE enabled the
        // kernel must let these execute (no #UD). Report the observed XCR0 and an
        // AVX instruction result back through the trap args.
        let mut xcr0: u64 = 0;
        let mut avx_out: u64 = 0;
        #[cfg(target_arch = "x86_64")]
        {
            core::arch::asm!(
                "xor ecx, ecx",
                "xgetbv",
                "shl rdx, 32", "or rax, rdx",
                "mov {x}, rax",
                x = out(reg) xcr0,
                lateout("rax") _, lateout("rcx") _, lateout("rdx") _,
                options(nostack),
            );
            // Execute AVX/AVX2 instructions: zero ymm, then store a constant.
            let mut outv = [0u64; 4];
            core::arch::asm!(
                "vpxor ymm0, ymm0, ymm0",
                "vpcmpeqd ymm1, ymm1, ymm1",
                "vmovdqu [{}], ymm1",
                "vzeroupper",
                in(reg) outv.as_mut_ptr(),
                out("ymm0") _, out("ymm1") _,
                options(nostack),
            );
            avx_out = if outv[0] == 0xffff_ffff_ffff_ffff { 1 } else { 0 };
        }
        let _ = trap(0xE2, xcr0, avx_out, 0);
        // #15: a fresh task must start with Linux-default FPU state: MXCSR=0x1f80
        // (all SSE exception masks set) and x87 FCW=0x037f. Execute an SSE op on
        // a denormal so a zeroed MXCSR would raise #XM instead of completing.
        let mut mxcsr: u32 = 0;
        let mut fcw: u16 = 0;
        #[cfg(target_arch = "x86_64")]
        {
            core::arch::asm!("stmxcsr [{}]", in(reg) &mut mxcsr, options(nostack));
            core::arch::asm!("fnstcw [{}]", in(reg) &mut fcw, options(nostack));
            let a: f32 = 1.0e-40; // denormal
            let mut r: f32 = 0.0;
            core::arch::asm!(
                "movss xmm0, [{a}]",
                "mulss xmm0, xmm0",
                "movss [{r}], xmm0",
                a = in(reg) &a, r = in(reg) &mut r,
                out("xmm0") _, options(nostack),
            );
        }
        let _ = trap(0xE3, mxcsr as u64, fcw as u64, 0);
        let r1 = trap(0x11, 0x101, 0, 0);
        let r2 = trap(0x12, 0x202, 0, 0);
        let r3 = trap(0x13, 0x303, 0, 0);
        // Final call carries the observed returns in the arg registers.
        let _ = trap(0xE0, r1, r2, r3);
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
