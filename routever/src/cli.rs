//! echocli — a consumer declaring `wants = ["echo"]`.
//!
//! init routes us a SEND cap to the provider's "echo" session; we look it up BY NAME
//! and speak the named protocol (`Echo::Shout`, `Echo::Shutdown`) — no ordinal and
//! no numeric opcode in the source. The whole point: neither side knows the other
//! was built, only the shared NAME "echo".
#![no_std]
#![no_main]
use easyrt as e;

const DECLARED: &[&[u8]] = &[b"echo"]; // the names we WANT, in manifest order

// Named protocol (mirrors echosrv). Values are the app's words, not method ids.
enum Echo { Shout(u64), Shutdown }
impl Echo { fn wire(self) -> u64 { match self { Echo::Shout(w) => w, Echo::Shutdown => 0 } } }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x7170); // ECHOCLI_UP
    let echo = match e::find_named_endpoint(DECLARED, b"echo") { Some(x) => x, None => { e::log(0x7171); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x7172); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x7173); e::exit(1) } };
    let got = e::call(echo, rep, Echo::Shout(0x1000).wire());
    if got == 0x1001 {
        let _ = e::send(echo, Echo::Shutdown.wire());
        e::log(0x7174); // CLI_OK
        e::exit(0)
    } else {
        e::log(0x717F | ((got & 0xffff) << 16));
        e::exit(1)
    }
}
