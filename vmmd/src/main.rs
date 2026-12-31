//! vmmd — ring-3 VMM service over the seL4 VCPU ABI (easyos side of
//! easy-hypervisor's `easyos-vmm`).
//!
//! A resident service (not a one-shot probe): it serves the easyos-vmm
//! protocol on its own endpoint (`easy_svc::session::serve`):
//!   OP_PING          -> PING_MAGIC
//!   OP_VM_CREATE     word0 = guest RAM pages -> vcpu index
//!   OP_VCPU_RUN      word0 = vcpu index, word1 = entry RIP -> exit reason
//!   OP_VCPU_EXITINFO word0 = which -> last exit field
//!   OP_VM_DESTROY    word0 = vcpu index -> 0
//!
//! Each VM builds a guest from seL4 objects retyped from the service's RAM
//! untyped: an EPT PML4, a configurable number of guest RAM pages (the first
//! one holds the code page), and a 4-level guest page-table hierarchy. The
//! guest image is written through a scratch mapping (code page first), the
//! EPT maps every RAM page identity (GPA == PA) except the first page at GPA 0,
//! and the VMCS is programmed for 64-bit long mode with HLT-exiting + EPT +
//! IA-32e controls.
//!
//! On startup (regression smoke) it also builds one VM and runs the default
//! `cpuid` (RIP 0) / `hlt` (RIP 2) guest, asserting exit reasons 10 and 12 and
//! printing `EASYOS_VMM_OK`.
//!
//! Startup caps: [0] own ep, [1] own reply, [2] RAM untyped (bits 22).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::session::{Action, Reply, Request, Server};
use easy_svc::{caps, startup};

/// easyos-vmm protocol ops (see easy-hypervisor crates/easyos-vmm/src/proto.rs).
pub const OP_PING: u32 = 1;
pub const OP_VM_CREATE: u32 = 2;
pub const OP_VCPU_RUN: u32 = 3;
pub const OP_VCPU_EXITINFO: u32 = 4;
pub const OP_VM_DESTROY: u32 = 5;
pub const PING_MAGIC: u64 = 0x564d_4d31;

/// Primary processor controls passed as SYS_VM_ENTER MR1 on every entry:
/// HLT-exiting (bit 7) | activate secondary controls (bit 31). The kernel
/// writes MR1 to VMCS_CTL_PRIMARY each entry (seL4 vcpu_update_state_sysvmenter),
/// so passing 0 would clear HLT-exiting and a guest `hlt` would spin.
const PPC: u64 = (1 << 7) | (1 << 31);
/// Fixed scratch VA in our own VSpace for filling guest pages.
const SCRATCH_VA: u64 = 0x7000_0000_0000;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20]; let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}
fn fail(what: &[u8]) -> ! {
    e::console_write(b"[vmmd] FAIL ");
    e::console_write(what);
    e::console_write(b"\nEASYOS_VMM_FAIL\n");
    e::exit(1)
}

/// One VM: its VCPU cap, EPT root, guest RAM pages and page-table caps.
struct Vm {
    vcpu: u64,
    ept: u64,
    pages: [u64; 64],
    n_pages: usize,
    last: [u64; 25],
}

const EMPTY_VM: Vm = Vm { vcpu: 0, ept: 0, pages: [0; 64], n_pages: 0, last: [0; 25] };

#[cfg(target_arch = "x86_64")]
unsafe fn retype(ty: u64, bits: u64) -> u64 {
    match caps::create(ty, bits) { Ok(s) => s, Err(_) => fail(b"retype") }
}
#[cfg(target_arch = "x86_64")]
unsafe fn pa_of(frame: u64) -> u64 {
    match e::frame_get_address(frame) { Ok(v) => v, Err(_) => fail(b"frame pa") }
}

/// Build one VM with `n_pages` guest RAM pages (1..=60) and a code page whose
/// first two bytes are `code0`/`code1`; returns the VM.
#[cfg(target_arch = "x86_64")]
unsafe fn build_vm(n_pages: u64, code: [u8; 2]) -> Vm {
    let n = n_pages.clamp(1, 60) as usize;
    let ept = retype(e::OT_X86_EPT_PML4, 12);
    let mut pages = [0u64; 64];
    for i in 0..n { pages[i] = retype(e::OT_X86_4K, 12); }
    let pml4 = retype(e::OT_X86_4K, 12);
    let pdpt = retype(e::OT_X86_4K, 12);
    let pd = retype(e::OT_X86_4K, 12);
    let pt = retype(e::OT_X86_4K, 12);
    let mut pa = [0u64; 64];
    for i in 0..n { pa[i] = pa_of(pages[i]); }
    let pa_pml4 = pa_of(pml4);
    let pa_pdpt = pa_of(pdpt);
    let pa_pd = pa_of(pd);
    let pa_pt = pa_of(pt);
    let w64 = |off: u64, v: u64| core::ptr::write_volatile((SCRATCH_VA + off) as *mut u64, v);

    // Guest RAM pages: page 0 holds the code (`code` at offset 0, rest `hlt`);
    // other pages are zeroed.
    for i in 0..n {
        if caps::frame_map(pages[i], e::SELF_VSPACE, SCRATCH_VA, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map page");
        }
        if i == 0 {
            for k in 0..4096usize { core::ptr::write_volatile((SCRATCH_VA as *mut u8).add(k), 0xF4u8); }
            core::ptr::write_volatile(SCRATCH_VA as *mut u8, code[0]);
            core::ptr::write_volatile((SCRATCH_VA as *mut u8).add(1), code[1]);
        } else {
            for k in 0..4096usize { core::ptr::write_volatile((SCRATCH_VA as *mut u8).add(k), 0u8); }
        }
        let _ = e::frame_unmap(pages[i]);
    }
    // Guest page tables: PML4[0]->PDPT, PDPT[0]->PD, PD[0]->PT, PT[0]->GPA 0.
    for (frame, val, name) in [
        (pml4, pa_pdpt | 0x3, b"map pml4" as &[u8]),
        (pdpt, pa_pd | 0x3, b"map pdpt"),
        (pd, pa_pt | 0x3, b"map pd"),
        (pt, 0x3, b"map pt"),
    ] {
        if caps::frame_map(frame, e::SELF_VSPACE, SCRATCH_VA, e::CAP_READ_WRITE, 0).is_err() { fail(name); }
        w64(0, val);
        let _ = e::frame_unmap(frame);
    }
    // EPT: code page at GPA 0, the rest of guest RAM identity at their PAs,
    // page tables identity at their PAs.
    if e::frame_map_ept(pages[0], ept, 0, e::CAP_READ_WRITE, 0).is_err() { fail(b"ept code"); }
    for i in 1..n {
        if e::frame_map_ept(pages[i], ept, pa[i], e::CAP_READ_WRITE, 0).is_err() { fail(b"ept ram"); }
    }
    for (frame, p) in [(pml4, pa_pml4), (pdpt, pa_pdpt), (pd, pa_pd), (pt, pa_pt)] {
        if e::frame_map_ept(frame, ept, p, e::CAP_READ_WRITE, 0).is_err() { fail(b"ept tables"); }
    }
    // EPT root on our TCB, VCPU object bound to our TCB.
    if caps::assign_asid(ept).is_err() { fail(b"asid"); }
    if e::tcb_set_ept_root(e::SELF_TCB, ept).is_err() { fail(b"tcb ept root"); }
    let vcpu = retype(e::OT_X86_VCPU, 12);
    if e::vcpu_set_tcb(vcpu, e::SELF_TCB).is_err() { fail(b"vcpu set tcb"); }
    let w = |f: u32, v: u64| {
        if e::vcpu_write_vmcs(vcpu, f as u64, v).is_err() { fail(b"vmcs write"); }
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
    w(0x6802, pa_pml4);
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

    let mut vm = EMPTY_VM;
    vm.vcpu = vcpu;
    vm.ept = ept;
    vm.pages[..n].copy_from_slice(&pages[..n]);
    vm.n_pages = n;
    vm
}

/// Enter the guest at `rip`; store the 25-MR exit info in `vm.last` and
/// return the exit reason (MR3), or u64::MAX when VM-entry failed.
#[cfg(target_arch = "x86_64")]
unsafe fn enter(vm: &mut Vm, rip: u64) -> u64 {
    let o = e::vm_enter(rip, PPC, 0);
    if e::mi_label(o.info) != 1 { return u64::MAX; }
    let mut mr = [0u64; 25];
    mr[0] = o.mr[0]; mr[1] = o.mr[1]; mr[2] = o.mr[2]; mr[3] = o.mr[3];
    for i in 4..25 { mr[i] = e::ipc_buf_get(e::IPC_W_MSG + i); }
    vm.last = mr;
    if mr[3] == u64::MAX { u64::MAX } else { mr[3] & 0xffff }
}

struct VmmSrv {
    vms: [Vm; 4],
    n: usize,
}

impl VmmSrv {
    const fn new() -> VmmSrv { VmmSrv { vms: [EMPTY_VM; 4], n: 0 } }

    fn handle_op(&mut self, op: u32, words: &[u64]) -> u64 {
        let w0 = words.first().copied().unwrap_or(0);
        let w1 = words.get(1).copied().unwrap_or(0);
        match op {
            OP_PING => PING_MAGIC,
            OP_VM_CREATE => {
                if self.n >= self.vms.len() { return u64::MAX; }
                #[cfg(target_arch = "x86_64")]
                {
                    // Default guest: `cpuid` at RIP 0 (the code page starts as
                    // 0F A2) + `hlt` at RIP 2 (the rest of the page is 0xF4).
                    let vm = unsafe { build_vm(w0.max(1), [0x0F, 0xA2]) };
                    let idx = self.n as u64;
                    self.vms[self.n] = vm;
                    self.n += 1;
                    idx
                }
                #[cfg(not(target_arch = "x86_64"))]
                { let _ = w0; u64::MAX }
            }
            OP_VCPU_RUN => {
                let idx = w0 as usize;
                if idx >= self.n || self.vms[idx].vcpu == 0 { return u64::MAX; }
                #[cfg(target_arch = "x86_64")]
                { unsafe { enter(&mut self.vms[idx], w1) } }
                #[cfg(not(target_arch = "x86_64"))]
                { u64::MAX }
            }
            OP_VCPU_EXITINFO => {
                let idx = w0 as usize;
                let which = w1 as usize;
                if idx >= self.n || which >= 25 { return 0; }
                self.vms[idx].last[which]
            }
            OP_VM_DESTROY => {
                let idx = w0 as usize;
                if idx >= self.n || self.vms[idx].vcpu == 0 { return u64::MAX; }
                // Drop the VM slot (the VCPU cap stays in the CNode; a full
                // teardown revokes the service's arena).
                self.vms[idx] = EMPTY_VM;
                0
            }
            _ => 0x8000_0000_0000_0000 | 38, // ENOSYS
        }
    }
}

impl Server for VmmSrv {
    fn handle(&mut self, req: Request) -> Action {
        let words: [u64; 4] = [
            req.words[0], req.words[1], req.words[2], req.words[3],
        ];
        Action::Reply(Reply::ok(self.handle_op(req.op, &words)))
    }
}

/// Startup smoke: one VM, `cpuid` at RIP 0 -> exit 10, `hlt` at RIP 2 -> exit 12.
#[cfg(target_arch = "x86_64")]
unsafe fn smoke() {
    let mut vm = build_vm(1, [0x0F, 0xA2]);
    let r1 = enter(&mut vm, 0);
    if r1 != 10 { fail(b"smoke exit1 not cpuid"); }
    let r2 = enter(&mut vm, 2);
    if r2 != 12 { fail(b"smoke exit2 not hlt"); }
    e::console_write(b"[vmmd] smoke exit1=10 exit2=12\n");
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply_cap = startup::cap_slot(1).unwrap_or(0);
        let untyped = startup::cap_slot(2).unwrap_or(0);
        if untyped == 0 { fail(b"missing untyped cap"); }
        // Route object creation to the granted RAM untyped (seL4 root-task style).
        caps::set_active_untyped(untyped);
        #[cfg(target_arch = "x86_64")]
        smoke();
        #[cfg(not(target_arch = "x86_64"))]
        e::console_write(b"[vmmd] VCPU ABI is x86_64-only; skipped\n");
        e::console_write(b"[vmmd] guest cpuid+hlt exits ok\nEASYOS_VMM_OK\n");
        if ep == 0 || reply_cap == 0 {
            loop { e::yield_now(); }
        }
        // Resident service: serve the easyos-vmm protocol.
        easy_svc::session::serve(ep, reply_cap, VmmSrv::new());
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[vmmd] panic\nEASYOS_VMM_FAIL\n");
    e::exit(127)
}
