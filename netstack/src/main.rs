#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;
use easyrt as e;
use easy_svc::{session, startup, Request, Server};

struct Srv;
impl Server for Srv {
    fn handle(&mut self, req: Request) -> session::Action {
        let _ = req;
        session::Action::Reply(session::Reply::err(easy_svc::errno::ENOSYS))
    }
}
#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    let ep = startup::cap_slot(0).unwrap_or(0);
    let rep = startup::cap_slot(1).unwrap_or(0);
    if ep == 0 || rep == 0 { e::console_write(b"[srv] missing caps\n"); e::exit(1); }
    session::serve(ep, rep, Srv)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { e::console_write(b"[srv] panic\n"); e::exit(127) }
