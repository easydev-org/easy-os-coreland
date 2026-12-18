//! delegver — shared trap-frame delegation regression (seL4-style handler).
//!
//! 1. Creates a Frame (shared trap-frame page), spawns deleg_guest (a raw
//!    `int 0x80` guest), binds the Frame with TCB.SetTrapFrame, registers itself
//!    as the handler (TCB.SetHandler) and starts the guest. On each handler
//!    notification it reads the arch register frame directly from the shared
//!    page, writes the translated return value + the next RIP (PC advance is
//!    done by the kernel on resume), and calls TCB.Resume. The guest must observe
//!    0x1000/0x2000/0x3000 in %rax across 3 back-to-back calls.
//! 2. Spawns deleg_bad (non-delegated) with the parent's tid in its STARTUP page
//!    and verifies its cross-task kill/set_handler/set_trap_frame/set_tls
//!    attacks are all denied (ownership gates).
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

fn main() -> ! {
    e::log(0x64A0); // DELEGVER_UP
    let notif = match e::create_notification(e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x64A1); e::exit(1) }
    };
    // ---- Part 1: delegated guest with a shared trap-frame page ----
    let g = match e::spawn_suspended(G) { Some(t) => t, None => { e::log(0x64A2); e::exit(1) } };
    let tf = match e::frame_create() { Some(f) => f, None => { e::log(0x64A3); e::exit(1) } };
    let tf_va = match e::map_frame(tf) { Some(v) => v, None => { e::log(0x64A4); e::exit(1) } };
    if !e::set_trap_frame(g, Some(tf)) { e::log(0x64A5); e::exit(1); }
    if !e::set_handler(g, notif) { e::log(0x64A6); e::exit(1); }
    if !e::start_task(g) { e::log(0x64A7); e::exit(1); }
    let mut calls = 0u64;
    let mut observed = [0u64; 3];
    let mut callee = [0u64; 3];
    let mut xgetbv_val = 0u64;
    let mut avx_val = 0u64;
    let mut mxcsr_val = 0u64;
    let mut fcw_val = 0u64;
    loop {
        let _ = e::wait_notify(notif);
        // Read the arch trap frame straight out of the shared page.
        let frame = e::slice_at(tf_va, 64 * 8);
        let rd = |idx: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..8 { v |= (frame[idx * 8 + k] as u64) << (k * 8); }
            v
        };
        let event = rd(e::TF_EVENT);
        if event != e::TF_EVENT_SYSCALL { break; }
        let nr = rd(reg::NR);
        if nr == 0xE0 {
            observed[0] = rd(reg::A0);
            observed[1] = rd(reg::A1);
            observed[2] = rd(reg::A2);
            let _ = e::resume_task(g);
            break;
        }
        if nr == 0xE1 {
            callee[0] = rd(reg::A0);
            callee[1] = rd(reg::A1);
            callee[2] = rd(reg::A2);
            let _ = e::resume_task(g);
            continue;
        }
        if nr == 0xE2 {
            xgetbv_val = rd(reg::A0);
            avx_val = rd(reg::A1);
            let _ = e::resume_task(g);
            continue;
        }
        if nr == 0xE3 {
            mxcsr_val = rd(reg::A0);
            fcw_val = rd(reg::A1);
            let _ = e::resume_task(g);
            continue;
        }
        // easyrt #3: unix_reg::PC must be RIP (17) and FLAGS must be rflags (19),
        // not CS(18). On x86 verify the saved frame's CS has user RPL=3 while PC
        // is a valid code address and FLAGS is nonzero.
        #[cfg(target_arch = "x86_64")]
        {
            let _unix_ok = e::unix_reg::PC == 17
                && e::unix_reg::FLAGS == 19
                && (rd(e::unix_reg::PC) > 0x1000)
                && (rd(18) & 3 == 3)
                && (rd(e::unix_reg::FLAGS) != 0);
            e::log(0x64D1 | ((_unix_ok as u64) << 16));
        }
        if nr == 0x14 {
            // #9: handler rewrites the callee-saved registers in the shared frame;
            // the guest must observe the new values after sysretq.
            let mut buf = [0u64; 64];
            for i in 0..64 {
                let mut v = 0u64;
                for k in 0..8 { v |= (frame[i * 8 + k] as u64) << (k * 8); }
                buf[i] = v;
            }
            #[cfg(target_arch = "x86_64")]
            {
                buf[0] = 0xAAAA0000AAAA0001;  // r15
                buf[1] = 0xAAAA0000AAAA0002;  // r14
                buf[2] = 0xAAAA0000AAAA0003;  // r13
                buf[3] = 0xAAAA0000AAAA0004;  // r12
                buf[8] = 0xAAAA0000AAAA0005;  // rbp
                buf[13] = 0xAAAA0000AAAA0006; // rbx
            }
            let dst = e::slice_at_mut(tf_va, 64 * 8);
            for i in 0..64 { for k in 0..8 { dst[i * 8 + k] = (buf[i] >> (k * 8)) as u8; } }
            let _ = e::resume_task(g);
            continue;
        }
        let ret = match nr { 0x11 => 0x1000, 0x12 => 0x2000, 0x13 => 0x3000, _ => 0xBAD };
        calls += 1;
        // Write the translated return value into the shared frame, then resume.
        let mut buf = [0u64; 64];
        for i in 0..64 {
            let mut v = 0u64;
            for k in 0..8 { v |= (frame[i * 8 + k] as u64) << (k * 8); }
            buf[i] = v;
        }
        buf[reg::NR] = ret;
        let dst = e::slice_at_mut(tf_va, 64 * 8);
        for i in 0..64 { for k in 0..8 { dst[i * 8 + k] = (buf[i] >> (k * 8)) as u8; } }
        if !e::resume_task(g) { e::log(0x64A8 | ((nr & 0xffff) << 16)); e::exit(1); }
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
    // #14 part 2: a second guest with a shared trap frame that executes UD2 must
    // be parked ST_FAULTED and deliver TF_EVENT_FAULT to the handler; the handler
    // then kills it (no kernel halt / no infinite spin).
    let u = match e::spawn_suspended(UD) { Some(t) => t, None => { e::log(0x64AB); e::exit(1) } };
    let utf = match e::frame_create() { Some(f) => f, None => { e::log(0x64AC); e::exit(1) } };
    let utv = match e::map_frame(utf) { Some(v) => v, None => { e::log(0x64AD); e::exit(1) } };
    if !e::set_trap_frame(u, Some(utf)) { e::log(0x64AE); e::exit(1); }
    if !e::set_handler(u, notif) { e::log(0x64AF); e::exit(1); }
    if !e::start_task(u) { e::log(0x64B3); e::exit(1); }
    let mut fault_ok = false;
    for _ in 0..8 {
        let _ = e::wait_notify(notif);
        let f2 = e::slice_at(utv, 64 * 8);
        let rd2 = |idx: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..8 { v |= (f2[idx * 8 + k] as u64) << (k * 8); }
            v
        };
        if rd2(e::TF_EVENT) == e::TF_EVENT_FAULT {
            // fault pc must be the UD2 address (nonzero) and the task is faulted
            fault_ok = rd2(e::TF_FAULT_PC) != 0 && e::task_state(u) == e::TASK_FAULTED;
            break;
        }
    }
    let _ = e::task_kill(u);
    // #13: a delegated guest that unmasks an SSE exception and executes divss 0/0
    // raises #XM (vector 19); the handler must receive TF_EVENT_FAULT (fault PC
    // nonzero, task parked ST_FAULTED) instead of the machine halting.
    #[cfg(target_arch = "x86_64")]
    let xm_ok = {
        let x = match e::spawn_suspended(XM) { Some(t) => t, None => { e::log(0x64CF); e::exit(1) } };
        let xtf = match e::frame_create() { Some(f) => f, None => { e::log(0x64CF); e::exit(1) } };
        let xva = match e::map_frame(xtf) { Some(v) => v, None => { e::log(0x64CF); e::exit(1) } };
        let ok_set = e::set_trap_frame(x, Some(xtf)) && e::set_handler(x, notif) && e::start_task(x);
        let mut ok = false;
        if ok_set {
            for _ in 0..8 {
                let _ = e::wait_notify(notif);
                let f3 = e::slice_at(xva, 64 * 8);
                let rd3 = |idx: usize| -> u64 {
                    let mut v = 0u64;
                    for k in 0..8 { v |= (f3[idx * 8 + k] as u64) << (k * 8); }
                    v
                };
                if rd3(e::TF_EVENT) == e::TF_EVENT_FAULT {
                    ok = rd3(e::TF_FAULT_PC) != 0 && e::task_state(x) == e::TASK_FAULTED;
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
