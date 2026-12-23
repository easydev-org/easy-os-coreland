//! skeletondemo — a NEW easyos userland server (skeleton).
//!
//! Copy this directory (`templates/server`) into
//! `build/deps/easy-os-servers/<your_service>/`, rename it, add it to the
//! workspace `members`, then implement `handle`.
//!
//! What you get for free from `easyrt`:
//!   * the per-client session loop (`serve_server_session`) — you never touch
//!     raw endpoints, reply capabilities, or the receive loop;
//!   * the one-word reply envelope (`Reply::ok` / `Reply::err`) so callers can
//!     tell "failed" from "returned 0";
//!   * liveness: a client that crashes is reaped, and a client's `call_checked`
//!     on your server times out / fails cleanly if you die.
//!
//! Protocol (define your own opcodes in a `proto` module shared with clients):
//!   request  = [op, ...words] and (optional) the caller's SharedBuffer cap;
//!   reply    = ONE word, Reply::ok(value) | Reply::err(errno).
//!
//! Build & test isolation (no full boot image needed):
//!   cd build/deps/easy-os-servers
//!   cargo build --release --offline -p skeletondemo
//!   bash tests/run_one.sh skeletondemo           # boots just this server + a mock client
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;
use e::Server; // the unified service abstraction

/// A small protocol: opcodes shared by server and clients. Keep them HERE (or in a
/// `proto` module) so both sides import the same constants — no magic numbers.
pub mod proto {
    pub const OP_PING: u32 = 1;      // arg ignored -> reply Ok(0xP0NG)
    pub const OP_ADD:  u32 = 2;      // words[0] = a, words[1] = b -> reply Ok(a+b)
    pub const OP_FAIL: u32 = 3;      // always replies Err(ERR_IO) — shows the envelope
}

/// Your server's state. One instance lives for the whole process; per-client state
/// is keyed by `req.session` (0..MAX_SESSIONS), so you can keep a `[T; MAX_SESSIONS]`.
struct SkeletonSrv {
    // e.g. per_session: [u64; e::MAX_SESSIONS],
}

impl Server for SkeletonSrv {
    fn handle(&mut self, req: e::Request) -> e::Action {
        // `req` is fully decoded for you:
        //   req.session : which client this is (per-client state index)
        //   req.op      : your opcode
        //   req.arg     : small scalar (or buffer length for dataspace ops)
        //   req.data    : Option<SharedBuffer> if the caller passed one (zero-copy)
        //   req.words   : remaining request words
        // Reply with an envelope; the runtime encodes + sends it to THIS caller only.
        let r: Result<u64, u32> = match req.op {
            proto::OP_PING => Ok(0x5030_4e47),
            proto::OP_ADD => {
                let a = req.words.first().copied().unwrap_or(0);
                let b = req.words.get(1).copied().unwrap_or(0);
                Ok(a.wrapping_add(b))
            }
            proto::OP_FAIL => Err(e::fs::ERR_IO),
            _ => Err(e::fs::ERR_INVAL),
        };
        match r {
            Ok(v) => e::Action::Reply(e::Reply::ok(v).word()),
            Err(errno) => e::Action::Reply(e::Reply::err(errno).word()),
        }
    }
}

/// Entry point. The kernel jumps here with a SysV stack. We:
///   1. find our OPEN endpoint (granted by init/launcher — capability, no id);
///   2. run the session server loop. Done.
#[allow(unsafe_code)] // only the #[no_mangle] entry symbol needs it
#[no_mangle]
pub extern "C" fn _start() -> ! {
    // The OPEN endpoint is the caller-granted Endpoint cap. `endpoint(manifest::endpoint::REQ)`
    // is the first (and usually only) Endpoint capability we were handed.
    let open_ep = match e::endpoint_named(manifest::endpoint::REQ) {
        Some(x) => x,
        None => { e::log(0xE001); e::exit(1) }
    };
    e::serve_server_session(open_ep, SkeletonSrv {
        // per_session: [0; e::MAX_SESSIONS],
    })
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
