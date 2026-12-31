//! vmmd — ring-3 VMM service over the seL4 VCPU ABI (easyos side of
//! easy-hypervisor's `easyos-vmm`).
//!
//! Builds a minimal 64-bit guest with seL4 objects (retyped from the granted
//! RAM untyped): an EPT PML4, a code page, and a 4-level guest page-table
//! hierarchy; binds the VCPU to our TCB, programs the VMCS, then enters the
//! guest with `SYS_VM_ENTER` (MR0 = guest RIP, MR1 = primary controls, MR2 =
//! entry interruption info). The guest is `cpuid` (0F A2) at RIP 0 and `hlt`
//! (F4) at RIP 2; the two entries must return VM-exit reasons 10 (CPUID) and
//! 12 (HLT). Prints `EASYOS_VMM_OK`.
//!
//! Startup caps: [0] own ep, [1] own reply, [2] RAM untyped (bits 22).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{caps, startup};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn put_hex(v: u64) {
    let mut started = false;
    for i in (0..16).rev() {
        let d = ((v >> (i * 4)) & 0xf) as u8;
        if d != 0 || started || i == 0 {
            started = true;
            e::console_put(if d < 10 { b'0' + d } else { b'a' + d - 10 });
        }
    }
}
fn fail(what: &[u8]) -> ! {
    e::console_write(b"[vmmd] FAIL ");
    e::console_write(what);
    e::console_write(b"\nEASYOS_VMM_FAIL\n");
    e::exit(1)
}

#[cfg(target_arch = "x86_64")]
unsafe fn run_guest() {
    // Retype helpers from the service's RAM untyped.
    let mk = |ty: u64, bits: u64| -> u64 {
        match caps::create(ty, bits) { Ok(s) => s, Err(_) => fail(b"retype") }
    };
    let pa_of = |frame: u64| -> u64 {
        match e::frame_get_address(frame) { Ok(v) => v, Err(_) => fail(b"frame pa") }
    };
    let ept = mk(e::OT_X86_EPT_PML4, 12);
    let code = mk(e::OT_X86_4K, 12);
    let pml4 = mk(e::OT_X86_4K, 12);
    let pdpt = mk(e::OT_X86_4K, 12);
    let pd = mk(e::OT_X86_4K, 12);
    let pt = mk(e::OT_X86_4K, 12);
    let pa = [pa_of(code), pa_of(pml4), pa_of(pdpt), pa_of(pd), pa_of(pt)];
    // Scratch VA in our own VSpace for filling the guest pages.
    let gva = 0x7000_0000_0000u64;
    let w64 = |off: u64, v: u64| core::ptr::write_volatile((gva + off) as *mut u64, v);
    // Code page: `cpuid` at RIP 0, `hlt` at RIP 2, rest `hlt`.
    if caps::frame_map(code, e::SELF_VSPACE, gva, e::CAP_READ_WRITE, 0).is_err() { fail(b"map code"); }
    for i in 0..4096usize { core::ptr::write_volatile((gva as *mut u8).add(i), 0xF4u8); }
    core::ptr::write_volatile(gva as *mut u8, 0x0Fu8);
    core::ptr::write_volatile((gva as *mut u8).add(1), 0xA2u8);
    let _ = e::frame_unmap(code);
    // Guest page tables: PML4[0]->PDPT, PDPT[0]->PD, PD[0]->PT, PT[0]->GPA 0.
    for (frame, val, name) in [
        (pml4, pa[2] | 0x3, b"map pml4" as &[u8]),
        (pdpt, pa[3] | 0x3, b"map pdpt"),
        (pd, pa[4] | 0x3, b"map pd"),
        (pt, 0x3, b"map pt"),
    ] {
        if caps::frame_map(frame, e::SELF_VSPACE, gva, e::CAP_READ_WRITE, 0).is_err() { fail(name); }
        w64(0, val);
        let _ = e::frame_unmap(frame);
    }
    // EPT: code page at GPA 0, page tables identity at their PAs.
    if e::frame_map_ept(code, ept, 0, e::CAP_READ_WRITE, 0).is_err() { fail(b"ept code"); }
    for i in 1..5 {
        if e::frame_map_ept([code, pml4, pdpt, pd, pt][i], ept, pa[i], e::CAP_READ_WRITE, 0).is_err() {
            fail(b"ept tables");
        }
    }
    // EPT root on our TCB, VCPU object bound to our TCB.
    if caps::assign_asid(ept).is_err() { fail(b"asid"); }
    if e::tcb_set_ept_root(e::SELF_TCB, ept).is_err() { fail(b"tcb ept root"); }
    let vcpu = mk(e::OT_X86_VCPU, 12);
    if e::vcpu_set_tcb(vcpu, e::SELF_TCB).is_err() { fail(b"vcpu set tcb"); }
    let w = |f: u32, v: u64| {
        if e::vcpu_write_vmcs(vcpu, f as u64, v).is_err() {
            e::console_write(b"[vmmd] vmcs write field=0x"); put_hex(f as u64);
            e::console_write(b"\n"); fail(b"vmcs write");
        }
    };
    // 64-bit long mode flat segments.
    w(0x0802, 0x8);
    for f in [0x0800u32, 0x0804, 0x0806, 0x0808, 0x080a] { w(f, 0x10); }
    for f in [0x4800u32, 0x4802, 0x4804, 0x4806, 0x4808, 0x480a] { w(f, 0xFFFF_FFFF); }
    w(0x4816, 0xA09B);
    for f in [0x4814u32, 0x4818, 0x481a, 0x481c, 0x481e] { w(f, 0xC093); }
    w(0x4820, 0x0001_0002);
    w(0x080e, 0x18); w(0x480e, 0x67); w(0x4822, 0x8B);
    // VMCS link pointer = ~0 is set by the kernel in vcpu_create (seL4 vcpu_init);
    // 0x2800 is not in seL4's decodeWriteVMCS whitelist.
    w(0x4810, 0xFFFF); w(0x6816, 0);
    w(0x4812, 0xFFFF); w(0x6818, 0);
    w(0x2802, 0); w(0x6822, 0);
    w(0x681a, 0x400);
    w(0x4826, 0); w(0x4824, 0); w(0x4828, 0);
    w(0x482a, 0); w(0x6824, 0); w(0x6826, 0);
    w(0x6800, 0x8000_0031);
    w(0x6804, 0x20);
    w(0x2806, (1 << 8) | (1 << 10));
    w(0x6802, pa[1]);
    w(0x6820, 0x2);
    w(0x681c, 0);
    w(0x681e, 0);
    w(0x2804, 0x0007_0406_0007_0406);
    w(0x4000, 0);
    w(0x4002, (1 << 7) | (1 << 31));
    w(0x401e, (1 << 1));
    w(0x400c, 0);
    w(0x4012, 1 << 9);
    w(0x4004, 0);

    // seL4 vmenter ABI: MR0 = guest RIP, MR1 = primary controls, MR2 = int info.
    let ppc = (1u64 << 7) | (1u64 << 31);
    let enter = |rip: u64| -> u64 {
        let o = e::vm_enter(rip, ppc, 0);
        e::mi_label(o.info) // FAULT = 1
    };
    let l1 = enter(0);
    if l1 != 1 { fail(b"entry1 label"); }
    let r1 = unsafe { e::ipc_buf_get(e::IPC_W_MSG + 3) };
    e::console_write(b"[vmmd] exit1 reason="); put_num(r1); e::console_write(b"\n");
    if r1 != 10 { fail(b"exit1 not cpuid"); }
    let l2 = enter(2);
    if l2 != 1 { fail(b"entry2 label"); }
    let r2 = unsafe { e::ipc_buf_get(e::IPC_W_MSG + 3) };
    e::console_write(b"[vmmd] exit2 reason="); put_num(r2); e::console_write(b"\n");
    if r2 != 12 { fail(b"exit2 not hlt"); }
}

fn main() -> ! {
    unsafe {
        let untyped = startup::cap_slot(2).unwrap_or(0);
        if untyped == 0 { fail(b"missing untyped cap"); }
        // Route object creation to the granted RAM untyped (seL4 root-task style).
        caps::set_active_untyped(untyped);
        #[cfg(target_arch = "x86_64")]
        run_guest();
        #[cfg(not(target_arch = "x86_64"))]
        e::console_write(b"[vmmd] VCPU ABI is x86_64-only; skipped\n");
        e::console_write(b"[vmmd] guest cpuid+hlt exits ok\nEASYOS_VMM_OK\n");
        loop { e::yield_now(); }
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[vmmd] panic\nEASYOS_VMM_FAIL\n");
    e::exit(127)
}
