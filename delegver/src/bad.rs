//! deleg_bad — a NON-delegated child that tries the cross-task attacks from
//! issue #5: kill its parent, register as its parent's handler, bind a trap
//! frame to it, set its TLS, and resume it. All must be DENIED by the kernel's
//! ownership checks (may_control). The parent's tid arrives via the STARTUP page.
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
    let handler_ok = e::set_delegate(tid, true);
    let tf_ok = e::set_fault_endpoint(tid, None);
    let tls_ok = e::set_tls(tid, 0);
    let res_ok = e::resume_task(tid);
    if !kill_ok && !handler_ok && !tf_ok && !tls_ok && !res_ok {
        e::log(0x64D0); // ISSUE5_DENIED_OK
        e::exit(0)
    } else {
        e::log(0x64DF | ((kill_ok as u64) << 16) | ((handler_ok as u64) << 17)
                     | ((tf_ok as u64) << 18) | ((tls_ok as u64) << 19) | ((res_ok as u64) << 20));
        e::exit(1)
    }
}
e::easy_entry!(main);
