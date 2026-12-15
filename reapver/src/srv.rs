//! reapver_srv — a per-client Session server built on the STOCK
//! `serve_server_session`, whose `accept()` calls `SessionTable::reap_dead()` each
//! pass. A client that crashes (dies without CLOSE) therefore has its session slot
//! reclaimed, so the table never fills. Serves op 1 = "increment & return".
#![no_std]
#![no_main]
use easyrt as e;

struct Srv {
    ctr: [u64; e::MAX_SESSIONS],
}

impl e::Server for Srv {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let s = req.session & (e::MAX_SESSIONS - 1);
        match req.op {
            1 => {
                self.ctr[s] += 1;
                e::Action::Reply(self.ctr[s])
            }
            _ => e::Action::Reply(0),
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let open_ep = match e::endpoint_named(manifest::endpoint::REQ) { Some(x) => x, None => { e::log(0x71B1); e::exit(1) } };
    e::serve_server_session(open_ep, Srv { ctr: [0; e::MAX_SESSIONS] })
}
