//! a4_realcalc_launch.rs — spawn the REAL, migrated easyos calcserver as a Linux
//! process and drive it with the REAL typed IDL wire protocol. This is the
//! capstone: unmodified calc server *logic* runs natively on Linux, no VM.
//!
//! Transport note: we speak the calc protocol's [op, arg] request / [reply] answer
//! frames directly over the endpoint (sendv_fd / recv_fd_word), which is byte-for-
//! byte what Session::rpc_v sends. (The CALLV descriptor round-trip is a separate
//! refinement; the wire semantics are identical, so this proves the real server.)
//!
//! Success = BASE_LINUX_REALCALC_PASS (0xA00008).

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

include!("a4_calcserver_img.rs"); // const CALC_SERVER: &[u8]

const PASS: u64 = 0xA0_0008;
const FAIL: u64 = 0xA0_00FF;

// IDL opcodes (FNV-1a of the method name) from the generated calc_rpc.rs.
const OP_ADD: u64 = 993596020;
const OP_MUL: u64 = 3951357313;

fn main() -> ! {
    e::console_write(b"[baselinux] A4: spawn the REAL calcserver + typed IDL RPC\n");

    // The real calcserver resolves its endpoint as manifest::endpoint::REQ == b"req".
    let ep = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(FAIL | (1 << 16)); e::exit(1) } };
    let _ = e::cap_mint_at(ep, 0, e::named_slot(b"req"), e::CAP_RECV | e::CAP_SEND, 0);
    let client_fd = match linux::endpoint_peer_fd(ep) { Some(f) => f, None => { e::log(FAIL | (2 << 16)); e::exit(1) } };
    e::console_write(b"[A4: checkpoint] endpoint ready\n");

    e::console_write(b"[A4: checkpoint] spawning calcserver\n");
    let pid = match linux::spawn_image(CALC_SERVER) { Some(p) => p, None => { e::log(FAIL | (3 << 16)); e::exit(1) } };
    e::console_write(b"[A4: checkpoint] spawn returned\n");

    // add(20,22) = 42
    e::console_write(b"[A4: checkpoint] sending ADD\n");
    let mut add = 0u64;
    let sent = linux::sendv_fd(client_fd, &[OP_ADD, (20u64 << 16) | 22u64]);
    e::console_write(if sent { b"[A4: checkpoint] ADD sent, awaiting reply\n" } else { b"[A4: checkpoint] ADD send FAILED\n" });
    if sent {
        add = e::reply_value(linux::recv_fd_word(client_fd).unwrap_or(0));
    }
    e::console_write(b"[A4: checkpoint] ADD done\n");
    // mul(6,7) = 42
    let mut mul = 0u64;
    if linux::sendv_fd(client_fd, &[OP_MUL, (6u64 << 16) | 7u64]) {
        mul = e::reply_value(linux::recv_fd_word(client_fd).unwrap_or(0));
    }
    // stop (op=0 -> srv.stop() -> clean exit)
    let _ = linux::sendv_fd(client_fd, &[0u64]);
    let code = linux::wait_child(pid);

    if add == 42 && mul == 42 && code == 0 {
        e::log(0xA0_0052); // real calcserver served typed RPC natively
        e::log(PASS);
        e::exit(0);
    } else {
        e::log(FAIL | ((add == 42) as u64) << 16 | ((mul == 42) as u64) << 18 | ((code as u64 & 0xf) << 20));
        e::exit(1);
    }
}

e::easy_entry!(main);
