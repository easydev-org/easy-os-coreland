//! echosrv — a provider service declaring `provides = ["echo"]`.
//!
//! init mints a session endpoint for "echo" and grants us the RECV side. We look it
//! up BY NAME (no ordinal literal), and serve an app-defined protocol:
//! `Echo::Shout { word }` -> `word+1`, `Echo::Shutdown` -> stop. No magic numbers:
//! the "method" is a named enum, and the endpoint is found by the name "echo".
#![no_std]
#![no_main]
use easyrt as e;

/// The session names this service declares in its manifest, in order. This is the
/// service's OWN contract — the same list init reads — so name->cap lookup needs no
/// shared numeric table.
const DECLARED: &[&[u8]] = &[b"echo"];

/// Named protocol messages (no numeric opcodes at the source level).
enum Echo { Shout(u64), Shutdown }

fn msg(w: u64) -> Echo { if w == 0 { Echo::Shutdown } else { Echo::Shout(w) } }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x7160); // ECHOSRV_UP
    let echo = match e::find_named_endpoint(DECLARED, b"echo") { Some(x) => x, None => { e::log(0x7161); e::exit(1) } };
    let mut served = 0u64;
    loop {
        match msg(e::recv(echo)) {
            Echo::Shutdown => break,
            Echo::Shout(w) => { e::reply(w + 1); served += 1; }
        }
    }
    e::log(0x7162 | ((served & 0xffff) << 16)); // SRV_SERVED n
    e::exit(0)
}
