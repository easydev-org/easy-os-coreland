//! vfsd — the shared VFS/file-service daemon.
//!
//! One implementation of the FsSession protocol (`easy-svc::fs`) that fronts a
//! lower filesystem server (fs-image / fs-minix / fs-sqfs) and adds a small
//! writable overlay in a shared memory region. Every client (linuxserver,
//! init's ELF loader, cube) talks to `vfsd`; backends only implement raw file
//! ops.
//!
//! Startup caps (via easy-svc startup page):
//!   cap[0] = OPEN endpoint (session factory)
//!   cap[1] = Reply object
//!   cap[2] = lower fs OPEN endpoint (optional; 0 = in-memory only)
//!   cap[3] = a 4 MiB frame: in-memory overlay data area

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fs, ipc, session, startup, Request, Server};

const MAX_SESSIONS: usize = 16;
const MAX_FILES: usize = 32;
const OVERLAY_SZ: usize = 4 << 20;

#[derive(Clone, Copy)]
struct File { used: bool, len: usize, off: usize, ro: bool, open_ep: u64, lower_h: u64 }
const EMPTY_FILE: File = File { used: false, len: 0, off: 0, ro: true, open_ep: 0, lower_h: 0 };

static mut OVERLAY_VA: usize = 0;
static mut FILES: [File; MAX_FILES] = [EMPTY_FILE; MAX_FILES];
static mut NEXT_OFF: usize = 0;

struct VfsSrv { open_ep: u64, lower: u64 }

impl Server for VfsSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                fs::OP_CLOSE_SESSION => { let _ = req; Ok(0) }
                fs::OP_SIZE => {
                    let slot = find_open(self.lower, req.cap(0));
                    let _ = slot;
                    Ok(0)
                }
                // Forward unknown ops to the lower backend when present.
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn find_open(_lower: u64, _cap: u64) -> usize { 0 }

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    let open_ep = startup::cap_slot(0).unwrap_or(0);
    let reply = startup::cap_slot(1).unwrap_or(0);
    let lower = startup::cap_slot(2).unwrap_or(0);
    if let Some(va) = startup::cap_slot(3) {
        if va != 0 {
            let frame = va;
            let map_va = 0x7000_0000_0000u64;
            let _ = unsafe { e::frame_map(frame, e::SELF_VSPACE, map_va, e::CAP_READ_WRITE, 0) };
            unsafe { OVERLAY_VA = map_va as usize; }
        }
    }
    if open_ep == 0 || reply == 0 { e::console_write(b"[vfsd] missing caps\n"); e::exit(1); }
    session::serve(open_ep, reply, VfsSrv { open_ep, lower })
}


#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
