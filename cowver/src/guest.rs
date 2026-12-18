//! cow_guest — a raw `int 0x80` guest loaded into a server-built VSpace (Frames +
//! VSpace.Map/Protect). Exercises issue #16: after the server protects the data
//! page read-only via VSPACE_PROTECT, the guest's next store must #PF (no stale
//! writable TLB entry), letting the server restore write access and resume.
#![no_std]
#![no_main]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }

const DATA: u64 = 0x80_0030_0000;

#[inline(always)]
unsafe fn trap(nr: u64, a0: u64) -> u64 {
    let r: u64;
    core::arch::asm!(
        "int $0x80",
        inlateout("rax") nr => r,
        in("rdi") a0,
        lateout("rcx") _, lateout("r11") _,
        options(nostack),
    );
    r
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        let p = DATA as *mut u64;
        core::ptr::write_volatile(p, 0x1111);
        // Tell the server: first write done; please protect the page RO.
        let _ = trap(0x10, 0x1111);
        // Second write MUST fault (page now RO). Server fixes it and resumes;
        // the faulting instruction re-executes and the store completes.
        core::ptr::write_volatile(p, 0x2222);
        let v = core::ptr::read_volatile(p);
        let _ = trap(0xE0, v);
    }
    loop { unsafe { core::arch::asm!("nop") } }
}
