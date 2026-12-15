//! echosrv — a provider service that declares `provides = ["echo"]`.
//!
//! init mints a session endpoint for "echo" and grants us the RECV side (as our
//! first Endpoint cap, since we declare no ifaces before it). We serve an
//! app-defined protocol init knows nothing about: recv a word, reply word+1.
//! Stops on control word 0 after serving. Success = SRV_OK.
#![no_std]
#![no_main]
use easyrt as e;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x7160); // ECHOSRV_UP
    // The routed "echo" session endpoint = our first (only) Endpoint cap.
    let echo = match e::find_endpoint_nth(0) { Some(x) => x, None => { e::log(0x7161); e::exit(1) } };
    let mut served = 0u64;
    loop {
        let w = e::recv(echo);
        if w == 0 { break; }         // client sent shutdown sentinel
        e::reply(w + 1);             // app protocol: echo+1
        served += 1;
    }
    e::log(0x7162 | ((served & 0xffff) << 16)); // SRV_SERVED n
    e::exit(0)
}
