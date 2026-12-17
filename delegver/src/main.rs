//! delegver — issue #4/#5/#6 regression: syscall delegation to a supervisor.
//!
//! 1. Spawns deleg_guest, registers itself as its Unix supervisor
//!    (set_unix_sup), then services 3 delegated calls + a final report call:
//!    reads the guest's parked register frame (sup_getregs), writes each return
//!    value (sup_set_ret), and verifies the guest observed 0x1000/0x2000/0x3000
//!    in %rax (issue #6: resume frame + PC advance across back-to-back calls).
//! 2. Spawns deleg_bad (non-delegated) with the parent's tid in its STARTUP page
//!    and verifies the child's cross-task attacks are all denied (issue #5).
//! Success marker: 0x64E0 DELEG_ALL_OK.
#![no_std]
#![no_main]
use easyrt as e;

const G: &[u8] = include_bytes!("deleg_guest.elf");
const B: &[u8] = include_bytes!("deleg_bad.elf");

// Arch GPR indices in the saved TrapFrame (mirror of the kernel's arch layout).
#[cfg(target_arch = "x86_64")]
mod reg { pub const NR: usize = 14; pub const A0: usize = 9; pub const A1: usize = 10; pub const A2: usize = 11; }
#[cfg(target_arch = "aarch64")]
mod reg { pub const NR: usize = 8; pub const A0: usize = 0; pub const A1: usize = 1; pub const A2: usize = 2; }
#[cfg(target_arch = "riscv64")]
mod reg { pub const NR: usize = 16; pub const A0: usize = 9; pub const A1: usize = 10; pub const A2: usize = 11; }

fn main() -> ! {
    e::log(0x64A0); // DELEGVER_UP
    let notif = match e::create_notification(e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x64A1); e::exit(1) }
    };
    // ---- Part 1: delegated guest ----
    let g = match e::spawn_suspended(G) { Some(t) => t, None => { e::log(0x64A2); e::exit(1) } };
    if !e::set_unix_sup(g, notif) { e::log(0x64A3); e::exit(1); }
    if !e::start_task(g) { e::log(0x64A4); e::exit(1); }
    let mut calls = 0u64;
    let mut observed = [0u64; 3];
    loop {
        let _ = e::wait_notify(notif);
        let nr = e::sup_getregs(g, reg::NR);
        if nr == u64::MAX { break; }
        if nr == 0xE0 {
            observed[0] = e::sup_getregs(g, reg::A0);
            observed[1] = e::sup_getregs(g, reg::A1);
            observed[2] = e::sup_getregs(g, reg::A2);
            let _ = e::sup_set_ret(g, 0);
            break;
        }
        let ret = match nr { 0x11 => 0x1000, 0x12 => 0x2000, 0x13 => 0x3000, _ => 0xBAD };
        calls += 1;
        if !e::sup_set_ret(g, ret) { e::log(0x64A5 | ((nr & 0xffff) << 16)); e::exit(1); }
        if calls > 8 { e::log(0x64A6); e::exit(1); }
    }
    let _ = e::task_kill(g);
    let deleg_ok = calls == 3 && observed[0] == 0x1000 && observed[1] == 0x2000 && observed[2] == 0x3000;
    e::log(0x64B0 | ((calls & 0xffff) << 16));
    e::log(0x64B1 | ((observed[0] & 0xffff) << 16));

    // ---- Part 2: ownership gates (issue #5) ----
    let me = e::self_tid();
    let mut tidstr = [0u8; 24];
    let mut v = me; let mut n = 0usize;
    let mut tmp = [0u8; 24];
    if v == 0 { tmp[0] = b'0'; n = 1; }
    while v > 0 { tmp[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    for k in 0..n { tidstr[k] = tmp[n - 1 - k]; }
    let page = e::build_startup_page(&[&tidstr[..n]], &[], &[]);
    let b = match e::spawn_suspended(B) { Some(t) => t, None => { e::log(0x64A7); e::exit(1) } };
    let mut mapped = true;
    match page {
        Some(s) => { if e::map_into(b, s, e::STARTUP_VA).is_none() { mapped = false; } }
        None => { mapped = false; }
    }
    if !mapped { e::log(0x64A8); e::exit(1); }
    let _ = e::start_task(b);
    let code = e::wait(b);
    let issue5_ok = code == 0;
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
