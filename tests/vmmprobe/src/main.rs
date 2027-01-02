//! vmmprobe — QEMU regression for the `vmmd` resident VMM service protocol.
//!
//! Exercises the easyos-vmm protocol over IPC on the IF_VMM (kind 24) cap:
//!   * PING -> PING_MAGIC;
//!   * VM_CREATE (1 page) -> vcpu index 0;
//!   * VCPU_RUN 0 at RIP 0 -> exit reason 10 (CPUID);
//!   * VCPU_EXITINFO 0 -> RIP 0; 3 -> exit reason 10;
//!   * VCPU_RUN 0 at RIP 2 -> exit reason 12 (HLT);
//!   * VCPU_EXITINFO 3 -> 12;
//!   * VM_CREATE again -> index 1, run cpuid -> 10 (two VMs coexist);
//!   * VM_DESTROY 0 -> 0; VCPU_RUN 0 -> u64::MAX (gone);
//!   * unknown op -> ENOSYS.
//! Prints VMMPROBE_OK / VMMPROBE_FAIL.
#![no_std]
#![no_main]
#![allow(unsafe_code, unused_unsafe)]
mod service;

use easyrt as e;
use easy_svc::{ipc, session, startup};

const OP_PING: u32 = 1;
const OP_VM_CREATE: u32 = 2;
const OP_VCPU_RUN: u32 = 3;
const OP_VCPU_INJECT: u32 = 6;
const OP_VCPU_INJECTED: u32 = 7;
const OP_VCPU_EXITINFO: u32 = 4;
const OP_VM_DESTROY: u32 = 5;
const PING_MAGIC: u64 = 0x564d_4d31;

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[vmmprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nVMMPROBE_FAIL\n");
    e::exit(1)
}
fn call(ep: u64, op: u32, words: &[u64]) -> session::Reply {
    let m = unsafe { ipc::call(ep, op as u64, words, &[]) };
    session::Reply(m.get(0))
}
fn ok(r: session::Reply) -> Result<u64, u32> {
    if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_VMM (vmmd).
        let vmm = startup::cap_slot(2).unwrap_or(0);
        if vmm == 0 { fail(b"missing vmm cap"); }
        if call(vmm, OP_PING, &[]).value() != PING_MAGIC { fail(b"ping"); }
        // The easyos-vmm exit-reason protocol (CPUID 10 / HLT 12) is the
        // x86_64 VMM ABI; on aarch64 the vmmd EL2 smoke (stage-2 + VCPU +
        // `hvc #0` -> VCPUFault) is asserted by tests/vmm_a64_smoke.sh.
        #[cfg(not(target_arch = "x86_64"))]
        {
            e::console_write(b"[vmmprobe] aarch64: vmmd ping ok (VMM ABI x86_64-only)\n");
            e::console_write(b"VMMPROBE_OK\n");
            loop { e::yield_now(); }
            #[allow(unreachable_code)]
            {}
        }
        // VM 0: 1 page, run cpuid at RIP 0, then hlt at RIP 2.
        // The first index may be > 0 when another service (zoned's P3.1 zone
        // VM backend) already created a VM in vmmd; the protocol only
        // requires distinct, increasing indices.
        let idx0 = match ok(call(vmm, OP_VM_CREATE, &[1])) { Ok(v) => v, Err(_) => fail(b"vm_create 0") };
        let r1 = ok(call(vmm, OP_VCPU_RUN, &[idx0, 0]));
        if r1 != Ok(10) { fail(b"run cpuid"); }
        if ok(call(vmm, OP_VCPU_EXITINFO, &[idx0, 0])) != Ok(0) { fail(b"exitinfo rip"); }
        if ok(call(vmm, OP_VCPU_EXITINFO, &[idx0, 3])) != Ok(10) { fail(b"exitinfo reason"); }
        let r2 = ok(call(vmm, OP_VCPU_RUN, &[idx0, 2]));
        if r2 != Ok(12) { fail(b"run hlt"); }
        if ok(call(vmm, OP_VCPU_EXITINFO, &[idx0, 3])) != Ok(12) { fail(b"exitinfo reason 2"); }
        // VM 1: a second VM coexists; run its cpuid.
        let idx1 = match ok(call(vmm, OP_VM_CREATE, &[2])) { Ok(v) => v, Err(_) => fail(b"vm_create 1") };
        if idx1 == idx0 { fail(b"vm index distinct"); }
        if ok(call(vmm, OP_VCPU_RUN, &[idx1, 0])) != Ok(10) { fail(b"run vm1 cpuid"); }
        // P2-2: virtual interrupt injection into a VCPU (x86: VM-entry
        // interruption-information field); query returns the injected vector.
        if ok(call(vmm, OP_VCPU_INJECT, &[idx1, 0x30])) != Ok(0) { fail(b"vcpu inject"); }
        if ok(call(vmm, OP_VCPU_INJECTED, &[idx1])) != Ok(0x30) { fail(b"vcpu injected query"); }
        // Destroy VM idx0: its VCPU is gone.
        if ok(call(vmm, OP_VM_DESTROY, &[idx0])) != Ok(0) { fail(b"destroy"); }
        if ok(call(vmm, OP_VCPU_RUN, &[idx0, 0])) != Ok(u64::MAX & 0x7fff_ffff_ffff_ffff) { fail(b"run destroyed"); }
        // Unknown op -> ENOSYS.
        if call(vmm, 999, &[]).errno() != easy_svc::errno::ENOSYS { fail(b"unknown op"); }
        e::console_write(b"[vmmprobe] vmmd protocol ok\n");
        e::console_write(b"VMMPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[vmmprobe] panic\nVMMPROBE_FAIL\n");
    e::exit(127)
}
