//! deleg_bad — a NON-delegated child that tries the cross-zone task-control
//! attacks from issue #5: kill its parent, read its parent's registers, hijack
//! its parent's syscalls, and force-resume it. All must be DENIED by the kernel's
//! ownership checks (may_control / is_supervisor_of).
//! The parent's tid arrives through the STARTUP page (argv[0]).
#![no_std]
#![no_main]
use easyrt as e;

fn main() -> ! {
    let mut buf = [0u8; 24];
    let n = e::startup_argv(0, &mut buf);
    let mut tid = 0usize;
    for k in 0..n {
        let c = buf[k];
        if c < b'0' || c > b'9' { break; }
        tid = tid * 10 + (c - b'0') as usize;
    }
    if tid == 0 { e::log(0x64C1); e::exit(2); }
    let kill_ok = e::task_kill(tid);
    let reg_ok = e::sup_getregs(tid, 0) != u64::MAX;
    let sup_ok = e::set_unix_sup(tid, 0);
    let ret_ok = e::sup_set_ret(tid, 0);
    // Denied means: kill false, getregs u64::MAX, set_unix_sup false, set_ret false.
    if !kill_ok && !reg_ok && !sup_ok && !ret_ok {
        e::log(0x64D0); // ISSUE5_DENIED_OK
        e::exit(0)
    } else {
        e::log(0x64DF | ((kill_ok as u64) << 16) | ((reg_ok as u64) << 17)
                     | ((sup_ok as u64) << 18) | ((ret_ok as u64) << 19));
        e::exit(1)
    }
}
e::easy_entry!(main);
