//! fork_guest — minimal guest for the #18 COW-fork reproduction.
//! syscall 0x10 ("fork": handler protects DATA RO and resumes), then store
//! RDI to DATA (COW write fault; handler maps a fresh RW frame and sets RDI to
//! 0x2222 parent / 0x3333 child), read DATA back, syscall 0xE0 with RDI=value.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        core::arch::asm!(
            "mov r12, 0x8000300000",
            "mov eax, 0x10",
            "mov edi, 0x1111",
            "int 0x80",
            "mov qword ptr [r12], rdi",
            "mov rdi, qword ptr [r12]",
            "mov eax, 0xE0",
            "int 0x80",
            "2: jmp 2b",
            out("rax") _, out("rdi") _, out("r12") _, out("rcx") _, out("r11") _,
        );
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
