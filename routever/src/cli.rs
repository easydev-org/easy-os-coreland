//! echocli — a consumer that declares `wants = ["echo"]`.
//!
//! init routes us a SEND cap to the provider's "echo" session (our first Endpoint
//! cap). We speak the app protocol (call 41 -> expect 42), then send the shutdown
//! sentinel. Success = CLI_OK; the whole point is that neither side was built with
//! knowledge of the other, only the shared NAME "echo".
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x7170); // ECHOCLI_UP
    let echo = match e::find_endpoint_nth(0) { Some(x) => x, None => { e::log(0x7171); e::exit(1) } };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x7172); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x7173); e::exit(1) } };
    let got = e::call(echo, rep, 41);
    if got == 42 {
        let _ = e::send(echo, 0); // shutdown sentinel
        e::log(0x7174);           // CLI_OK
        e::exit(0)
    } else {
        e::log(0x717F | ((got & 0xffff) << 16));
        e::exit(1)
    }
}
