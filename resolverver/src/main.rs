//! resolverver — fault-supervision (auto-restart) test, root task.
//!
//! Plays init's supervisor role using the new SDK primitives, proving the whole
//! supervision path end-to-end without a full manifest boot:
//!
//!   1. spawn srv1 (which crashes after binding the caller) and register ourselves
//!      as its fault supervisor;
//!   2. the client calls srv1 -> gets CALL_PEER_DIED (liveness);
//!   3. we poll notify_try + task_state, see ST_FAULTED, kill the dead task and
//!      RESPAWN as srv2 (the healthy instance) — exactly what init does;
//!   4. the client retries and now gets 0x600D.
//!
//! Success = RESTART_OK (0x7190): "the service crashed" became "the service is
//! back", automatically.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const SRV1: &[u8] = include_bytes!("srv1.elf");
const SRV2: &[u8] = include_bytes!("srv2.elf");
const CLI: &[u8] = include_bytes!("cli.elf");

fn main() -> ! {
    e::log(0x71C0); // LAUNCH
    let req_slot = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71C1); e::exit(1) }
    };
    // seL4 fault endpoint for the fault-supervision loop (badge = faulting tid).
    let notif = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x71C2); e::exit(1) }
    };
    let fault_ep_id = e::cap_objid(notif).unwrap_or(0);

    let mut srv = match e::spawn_suspended(SRV1) { Some(t) => t, None => { e::log(0x71C3); e::exit(1) } };
    let _ = e::cap_mint_at(req_slot, srv, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV | e::CAP_GRANT, 0);
    let _ = e::set_fault_endpoint(srv, Some(notif));
    let _ = e::start_task(srv);
    e::log(0x71C4 | ((srv as u64 & 0xffff) << 16)); // SRV1 spawned

    let cli = match e::spawn_suspended(CLI) { Some(t) => t, None => { e::log(0x71C5); e::exit(1) } };
    let _ = e::cap_mint_at(req_slot, cli, e::named_slot(manifest::endpoint::REQ), e::CAP_SEND | e::CAP_GRANT, 0);
    let _ = e::start_task(cli);

    let mut restarts = 0u64;
    loop {
        if !e::task_alive(cli) { break; }
        // Drain fault endpoint events: the faulting tid is the message badge.
        let mut fw = [0u64; 4];
        if fault_ep_id != 0 && e::recvv_nb(fault_ep_id, &mut fw) > 0 {
            let ftid = e::msg_badge() as usize;
            if srv != 0 && ftid == srv {
                let _ = e::task_kill(srv);
                restarts += 1;
                e::log(0x71C6 | ((restarts & 0xffff) << 16)); // RESTARTING n
                // Respawn the HEALTHY instance.
                match e::spawn_suspended(SRV2) {
                    Some(t) => {
                        srv = t;
                        let _ = e::cap_mint_at(req_slot, srv, e::named_slot(manifest::endpoint::REQ), e::CAP_RECV | e::CAP_GRANT, 0);
                        e::set_fault_endpoint(srv, Some(notif));
                        let _ = e::start_task(srv);
                        e::log(0x71C7 | ((t as u64 & 0xffff) << 16)); // SRV2 spawned
                    }
                    None => { e::log(0x71C8); }
                }
            }
        }
        e::sleep(1);
    }

    let code = e::wait(cli) as i64;
    if code == 0 && restarts >= 1 {
        e::log(0x7190); // RESTART_OK
        e::exit(0)
    } else {
        e::log(0x719F | ((restarts & 0xf) << 16) | ((code as u64 & 0xf) << 20));
        e::exit(1)
    }
}

e::easy_entry!(main);
