//! huge_guest — accesses a 2 MiB huge Frame mapped at a 2 MiB-aligned VA.
//! Writes/reads the last qword of the huge page, reports via syscall 0xE0, then
//! (after the supervisor protects the huge leaf RO) writes again -> #PF; the
//! supervisor restores RW and the store re-executes; reports via 0xE1.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        core::arch::asm!(
            "mov r12, 0x8020000000",
            "mov qword ptr [r12 + 0x1ffff8], 0x1111aaaa",
            "mov rdi, qword ptr [r12 + 0x1ffff8]",
            "mov eax, 0xE0",
            "int 0x80",
            "mov qword ptr [r12], 0x2222bbbb",
            "mov rdi, qword ptr [r12]",
            "mov eax, 0xE1",
            "int 0x80",
            "2: jmp 2b",
            out("rax") _, out("rdi") _, out("r12") _, out("rcx") _, out("r11") _,
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
