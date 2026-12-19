//! delegver — syscall/fault delegation regression on the seL4 fault endpoint.
//!
//! 1. Spawns deleg_guest (a raw `int 0x80` guest), binds its fault endpoint
//!    (TCB.SetFaultEndpoint) and enables syscall delegation (TCB.SetDelegate).
//!    Every guest trap arrives as a one-shot Call (word 0 = 3 syscall / 1-2
//!    fault, badge = guest tid). The handler reads the guest's TCB register
//!    context with `read_regs`, writes a translated return value with
//!    `write_regs`, and resumes the guest with one-shot `reply`. The guest
//!    observes 0x1000/0x2000/0x3000 in %rax across 3 back-to-back calls.
//! 2. Spawns deleg_bad (non-delegated) with the parent's tid in its STARTUP page
//!    and verifies its cross-task kill/set_delegate/set_tls/resume attacks are
//!    all denied (ownership gates).
//! Success marker: 0x64E0 DELEG_ALL_OK.
#![no_std]
#![no_main]
use easyrt as e;

const G: &[u8] = include_bytes!("deleg_guest.elf");
const B: &[u8] = include_bytes!("deleg_bad.elf");
const UD: &[u8] = include_bytes!("deleg_ud.elf");
#[cfg(target_arch = "x86_64")]
const XM: &[u8] = include_bytes!("deleg_xm.elf");

#[cfg(target_arch = "x86_64")]
mod reg {
    pub const NR: usize = 14; // rax
    pub const A0: usize = 9;  // rdi
    pub const A1: usize = 10; // rsi
    pub const A2: usize = 11; // rdx
}
#[cfg(target_arch = "aarch64")]
mod reg {
    pub const NR: usize = 8;  // x8
    pub const A0: usize = 0;
    pub const A1: usize = 1;
    pub const A2: usize = 2;
}
#[cfg(target_arch = "riscv64")]
mod reg {
    pub const NR: usize = 16; // a7
    pub const A0: usize = 9;  // a0
    pub const A1: usize = 10; // a1
    pub const A2: usize = 11; // a2
}

const NWORDS: usize = 64;

fn main() -> ! {
    e::log(0x64A0); // DELEGVER_UP
    let ep = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x64A1); e::exit(1) }
    };
    let ep_id = match e::cap_objid(ep) { Some(x) => x, None => { e::log(0x64A1); e::exit(1) } };
    // ---- Part 1: delegated guest on the fault endpoint ----
    let g = match e::spawn_suspended(G) { Some(t) => t, None => { e::log(0x64A2); e::exit(1) } };
    if !e::set_fault_endpoint(g, Some(ep)) { e::log(0x64A5); e::exit(1); }
    if !e::set_delegate(g, true) { e::log(0x64A6); e::exit(1); }
    if !e::start_task(g) { e::log(0x64A7); e::exit(1); }
    let mut calls = 0u64;
    let mut observed = [0u64; 3];
    let mut callee = [0u64; 3];
    let mut xgetbv_val = 0u64;
    let mut avx_val = 0u64;
    let mut mxcsr_val = 0u64;
    let mut fcw_val = 0u64;
    loop {
        let mut w = [0u64; 8];
        let n = e::recvv(ep_id, &mut w);
        if n == 0 || n == usize::MAX { e::log(0x64A7); e::exit(1); }
        let tid = e::msg_badge() as usize;
        if w[0] != e::FAULT_SYSCALL { break; }
        let mut buf = [0u64; NWORDS];
        let rn = e::read_regs(tid, &mut buf).unwrap_or(0);
        if rn == 0 { e::log(0x64A8); e::exit(1); }
        let nr = buf[reg::NR];
        if nr == 0xE0 {
            observed[0] = buf[reg::A0];
            observed[1] = buf[reg::A1];
            observed[2] = buf[reg::A2];
            let _ = e::write_regs(tid, &buf[..rn]);
            let _ = e::reply(0);
            break;
        }
        if nr == 0xE1 {
            callee[0] = buf[reg::A0];
            callee[1] = buf[reg::A1];
            callee[2] = buf[reg::A2];
            let _ = e::write_regs(tid, &buf[..rn]);
            let _ = e::reply(0);
            continue;
        }
        if nr == 0xE2 {
            xgetbv_val = buf[reg::A0];
            avx_val = buf[reg::A1];
            let _ = e::write_regs(tid, &buf[..rn]);
            let _ = e::reply(0);
            continue;
        }
        if nr == 0xE3 {
            mxcsr_val = buf[reg::A0];
            fcw_val = buf[reg::A1];
            let _ = e::write_regs(tid, &buf[..rn]);
            let _ = e::reply(0);
            continue;
        }
        // easyrt #3: unix_reg::PC must be RIP (17) and FLAGS must be rflags (19),
        // not CS(18). On x86 verify the saved frame's CS has user RPL=3 while PC
        // is a valid code address and FLAGS is nonzero.
        #[cfg(target_arch = "x86_64")]
        {
            let _unix_ok = e::unix_reg::PC == 17
                && e::unix_reg::FLAGS == 19
                && (buf[e::unix_reg::PC] > 0x1000)
                && (buf[18] & 3 == 3)
                && (buf[e::unix_reg::FLAGS] != 0);
            e::log(0x64D1 | ((_unix_ok as u64) << 16));
        }
        if nr == 0x14 {
            // #9: handler rewrites the callee-saved registers in the TCB register
            // context; the guest must observe the new values after resume.
            #[cfg(target_arch = "x86_64")]
            {
                buf[0] = 0xAAAA0000AAAA0001;  // r15
                buf[1] = 0xAAAA0000AAAA0002;  // r14
                buf[2] = 0xAAAA0000AAAA0003;  // r13
                buf[3] = 0xAAAA0000AAAA0004;  // r12
                buf[8] = 0xAAAA0000AAAA0005;  // rbp
                buf[13] = 0xAAAA0000AAAA0006; // rbx
            }
            let _ = e::write_regs(tid, &buf[..rn]);
            let _ = e::reply(0);
            continue;
        }
        let ret = match nr { 0x11 => 0x1000, 0x12 => 0x2000, 0x13 => 0x3000, _ => 0xBAD };
        calls += 1;
        buf[reg::NR] = ret;
        let _ = e::write_regs(tid, &buf[..rn]);
        if !e::reply(0) { e::log(0x64A8 | ((nr & 0xffff) << 16)); e::exit(1); }
        if calls > 8 { e::log(0x64A9); e::exit(1); }
    }
    let _ = e::task_kill(g);
    #[cfg(target_arch = "x86_64")]
    let callee_ok = callee[0] == 0xAAAA0000AAAA0004 && callee[1] == 0xAAAA0000AAAA0003 && callee[2] == 0xAAAA0000AAAA0006;
    #[cfg(not(target_arch = "x86_64"))]
    let callee_ok = true;
    // #12: register API + TLS + exit-code query.
    let mut rbuf = [0u64; 64];
    let rr = e::read_regs(g, &mut rbuf).unwrap_or(0);
    let wr = e::write_regs(g, &rbuf[..22]).unwrap_or(0);
    let regs_ok = rr > 0 && wr == 22;
    let tls_ok = e::set_tls(g, 0x1234_5678) && e::get_tls(g) == Some(0x1234_5678);
    e::log(0x64C6 | ((observed[0] & 0xffff) << 16));
    e::log(0x64C7 | ((observed[1] & 0xffff) << 16));
    e::log(0x64C8 | ((observed[2] & 0xffff) << 16));
    e::log(0x64C0 | ((callee[0] & 0xffff) << 16));
    e::log(0x64C1 | ((callee[1] & 0xffff) << 16));
    e::log(0x64C2 | ((callee[2] & 0xffff) << 16));
    e::log(0x64C3 | (((rr as u64) & 0xffff) << 16));
    e::log(0x64C4 | (((wr as u64) & 0xffff) << 16));
    e::log(0x64C5 | ((tls_ok as u64) << 16) | ((regs_ok as u64) << 17) | ((callee_ok as u64) << 18));
    #[cfg(target_arch = "x86_64")]
    let avx_ok = xgetbv_val == 7 && avx_val == 1;
    #[cfg(not(target_arch = "x86_64"))]
    let avx_ok = true;
    #[cfg(target_arch = "x86_64")]
    let fpu_ok = mxcsr_val == 0x1f80 && fcw_val == 0x037f;
    #[cfg(not(target_arch = "x86_64"))]
    let fpu_ok = true;
    // #14 part 2: a second guest that executes UD2 must deliver a fault
    // message (kind 1/2) to the handler fault endpoint; the handler then kills
    // it (no kernel halt / no infinite spin).
    let u = match e::spawn_suspended(UD) { Some(t) => t, None => { e::log(0x64AB); e::exit(1) } };
    if !e::set_fault_endpoint(u, Some(ep)) { e::log(0x64AE); e::exit(1); }
    if !e::start_task(u) { e::log(0x64B3); e::exit(1); }
    let mut fault_ok = false;
    for _ in 0..8 {
        let mut fw = [0u64; 8];
        let n = e::recvv(ep_id, &mut fw);
        if n == 0 || n == usize::MAX { break; }
        if fw[0] == e::FAULT_VM || fw[0] == e::FAULT_USER {
            let tid = e::msg_badge() as usize;
            let mut rb = [0u64; NWORDS];
            let rr = e::read_regs(tid, &mut rb).unwrap_or(0);
            fault_ok = fw[2] != 0 && rr > 0 && rb[e::unix_reg::PC] != 0 && e::task_state(tid) == e::TASK_BLOCKED;
            break;
        }
    }
    let _ = e::task_kill(u);
    // #13: a delegated guest that unmasks an SSE exception and executes divss 0/0
    // raises #XM (vector 19); the handler must receive a FAULT message (fault PC
    // nonzero, task parked ST_FAULTED) instead of the machine halting.
    #[cfg(target_arch = "x86_64")]
    let xm_ok = {
        let x = match e::spawn_suspended(XM) { Some(t) => t, None => { e::log(0x64CF); e::exit(1) } };
        let ok_set = e::set_fault_endpoint(x, Some(ep)) && e::start_task(x);
        let mut ok = false;
        if ok_set {
            for _ in 0..8 {
                let mut fw = [0u64; 8];
                let n = e::recvv(ep_id, &mut fw);
                if n == 0 || n == usize::MAX { break; }
                if fw[0] == e::FAULT_VM || fw[0] == e::FAULT_USER {
                    let tid = e::msg_badge() as usize;
                    let mut rb = [0u64; NWORDS];
                    let rr = e::read_regs(tid, &mut rb).unwrap_or(0);
                    ok = fw[2] != 0 && rr > 0 && rb[e::unix_reg::PC] != 0 && e::task_state(tid) == e::TASK_BLOCKED;
                    break;
                }
            }
        }
        let _ = e::task_kill(x);
        ok
    };
    #[cfg(not(target_arch = "x86_64"))]
    let xm_ok = true;
    let deleg_ok = calls == 3 && observed[0] == 0x1000 && observed[1] == 0x2000 && observed[2] == 0x3000
        && callee_ok && regs_ok && tls_ok && avx_ok && fpu_ok && fault_ok && xm_ok;
    e::log(0x64C9 | ((xgetbv_val & 0xffff) << 16));
    e::log(0x64CA | ((avx_ok as u64) << 16));
    e::log(0x64CC | ((mxcsr_val & 0xffff) << 16));
    e::log(0x64CD | ((fcw_val & 0xffff) << 16));
    e::log(0x64CE | ((fpu_ok as u64) << 16));
    e::log(0x64CF | ((xm_ok as u64) << 16));

    e::log(0x64B0 | ((calls & 0xffff) << 16));
    e::log(0x64B1 | ((observed[0] & 0xffff) << 16));

    // ---- Part 2: ownership gates ----
    let me = e::self_tid();
    let mut tidstr = [0u8; 24];
    let mut v = me; let mut n = 0usize;
    let mut tmp = [0u8; 24];
    if v == 0 { tmp[0] = b'0'; n = 1; }
    while v > 0 { tmp[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for k in 0..n { tidstr[k] = tmp[n - 1 - k]; }
    let page = e::build_startup_page(&[&tidstr[..n]], &[], &[]);
    let b = match e::spawn_suspended(B) { Some(t) => t, None => { e::log(0x64AA); e::exit(1) } };
    let mut mapped = true;
    match page {
        Some(s) => { if e::map_into(b, s, e::STARTUP_VA).is_none() { mapped = false; } }
        None => { mapped = false; }
    }
    if !mapped { e::log(0x64AB); e::exit(1); }
    let _ = e::start_task(b);
    let code = e::wait(b);
    let exit_ok = e::task_exit_code(b) == Some(0);
    let issue5_ok = code == 0 && exit_ok;
    e::log(0x64B2 | (((code as u64) & 0xffff) << 16));
    if deleg_ok && issue5_ok {
        e::log(0x64E0); // DELEG_ALL_OK
        e::exit(0)
    } else {
        e::log(0x64EF);
        e::exit(1)
    }
}
e::easy_entry!(main);
