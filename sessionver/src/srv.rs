//! sessionver_srv — per-client Session demo (server) as a real `Server` impl.
//! Per-session state is a `[u64; MAX_SESSIONS]` keyed by `req.session` — the trait
//! gives the session index, the service owns its own per-client state.
#![no_std]
#![no_main]
use easyrt as e;

struct CounterSrv { counter: [u64; e::MAX_SESSIONS] }

impl e::Server for CounterSrv {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let s = req.session;
        match req.op {
            1 => { self.counter[s] += 1; e::Action::Reply(self.counter[s]) }
            2 => { self.counter[s] = self.counter[s].saturating_sub(1); e::Action::Reply(self.counter[s]) }
            3 => e::Action::Reply(self.counter[s]),
            _ => e::Action::Reply(0),
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x6301); // SESSION_SRV_UP
    let open_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x63B0); e::exit(1) } };
    e::serve_server_session(open_ep, CounterSrv { counter: [0; e::MAX_SESSIONS] })
}
