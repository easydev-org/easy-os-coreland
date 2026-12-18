//! huge_guest — accesses a 2 MiB huge Frame mapped at a 2 MiB-aligned VA.
//! Writes/reads the last qword of the huge page, reports via syscall 0xE0, then
//! (after the supervisor protects the huge leaf RO) writes again -> #PF; the
//! supervisor restores RW and the store re-executes; reports via 0xE1.
//! Arch-portable: the huge VA and trap ABI differ per architecture.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[cfg(target_arch = "x86_64")]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        core::arch::asm!(
            "mov r12, 0x8040000000",
            "mov qword ptr [r12 + 0x1ffff8], 0x5a5",
            "mov rdi, qword ptr [r12 + 0x1ffff8]",
            "mov eax, 0xE0",
            "int 0x80",
            "mov qword ptr [r12], 0x3c3",
            "mov rdi, qword ptr [r12]",
            "mov eax, 0xE1",
            "int 0x80",
            "2: jmp 2b",
            out("rax") _, out("rdi") _, out("r12") _, out("rcx") _, out("r11") _,
            options(nostack),
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}

#[cfg(target_arch = "aarch64")]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        core::arch::asm!(
            // x9 = 0x80_4000_0000 (HUGE_VA)
            "movz x9, #0x4000, lsl #16",
            "movk x9, #0x80, lsl #32",
            // x10 = HUGE_VA + 0x1ffff8 (last qword of the 2 MiB page)
            "movz x10, #0x20, lsl #16",
            "add x10, x9, x10",
            "sub x10, x10, #8",
            "movz x11, #0x5a5",
            "str x11, [x10]",
            "ldr x0, [x10]",
            "movz x8, #0xE0",
            "svc #0",
            "movz x11, #0x3c3",
            "str x11, [x9]",
            "ldr x0, [x9]",
            "movz x8, #0xE1",
            "svc #0",
            "2: b 2b",
            out("x0") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _,
            options(nostack),
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        core::arch::asm!(
            // t2 = 0x20_4000_0000 (HUGE_VA)
            "addi t2, x0, 0x20",
            "slli t2, t2, 32",
            "lui t3, 0x40000",
            "add t2, t2, t3",
            // t3 = HUGE_VA + 0x1ffff8
            "lui t3, 0x200",
            "addi t3, t3, -8",
            "add t3, t2, t3",
            "addi t4, x0, 0x5a5",
            "sd t4, 0(t3)",
            "ld a0, 0(t3)",
            "addi a7, x0, 0xe0",
            "ecall",
            "addi t4, x0, 0x3c3",
            "sd t4, 0(t2)",
            "ld a0, 0(t2)",
            "addi a7, x0, 0xe1",
            "ecall",
            "2: j 2b",
            out("t2") _, out("t3") _, out("t4") _, out("a0") _, out("a7") _,
            options(nostack),
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
