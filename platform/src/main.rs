//! platform — ring-3 device inventory server.
//!
//! Serves the inventory of virtio-mmio devices discovered by init (passed as
//! startup cap[2..] = one 4 KiB device Frame per discovered device, plus a
//! startup env `PLATFORM_DEVS=<did>:<off>,...`), so drivers can request their
//! MMIO Frame by virtio DeviceID over IF_PLATFORM instead of relying on init's
//! internal `VirtioDevice` wiring.
//!
//! Startup caps: [0] OwnEndpoint, [1] OwnReply, [2..2+N] device MMIO Frames.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};
use platform::{Inventory, OP_DEVICE_BY_ID, OP_DEVICE_COUNT, OP_INFO, OP_IRQ_ISSUE, OP_LIST};

struct PlatformSrv {
    inv: Inventory,
    /// Startup cap slots for the device frames (indexed like the inventory).
    frames: [u64; platform::MAX_DEVICES],
    nframes: usize,
    /// seL4 IRQControl capability (delegated by init; slot 3).
    irq_control: u64,
}

impl Server for PlatformSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            OP_DEVICE_COUNT => Ok(self.inv.len() as u64),
            OP_INFO => Ok(self.inv.info_word()),
            OP_LIST => {
                let i = req.word(0) as usize;
                Ok(self.inv.at(i).map(|d| d.did as u64 | ((d.window_off as u64) << 16)).unwrap_or(u64::MAX))
            }
            OP_DEVICE_BY_ID => {
                match self.inv.by_id(req.word(0) as u8) {
                    Some(_) => {
                        // Find the frame slot registered for this did (frames
                        // are listed in the same order as the inventory).
                        let mut slot = 0u64;
                        for k in 0..self.inv.len() {
                            if let Some(d) = self.inv.at(k) {
                                if d.did == req.word(0) as u8 && k < self.nframes {
                                    slot = self.frames[k];
                                    break;
                                }
                            }
                        }
                        if slot == 0 { Err(easy_svc::errno::ENOENT) }
                        else { return session::Action::ReplyCaps(session::Reply::ok(0), [slot, 0, 0], 1); }
                    }
                    None => Err(easy_svc::errno::ENOENT),
                }
            }
            OP_IRQ_ISSUE => unsafe {
                // seL4 IRQControl is non-derivable; the root task issues the
                // IRQHandler on request (IF_INIT_CTL OP_IRQ_ISSUE) and
                // transfers the resulting capability back to us, which we
                // forward to the caller via the reply receive slot.
                if self.irq_control == 0 { Err(easy_svc::errno::ENOSYS) } else {
                    let words = [req.word(0), req.word(1), req.word(2)];
                    e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
                    let info = e::mi_new(easy_svc::initctl::OP_IRQ_ISSUE as u64, 0, 0, 3);
                    e::call(self.irq_control, info, &words, &[]);
                    let mut rep = [0u64; 2];
                    let _ = e::ipc_get_msg(&mut rep);
                    let r = session::Reply(rep[0]);
                    if r.is_err() { Err(r.errno()) } else {
                        let slot = easy_svc::ipc::RECV_SLOT;
                        if e::debug_cap_identify(slot) != 16 {
                            let _ = e::cnode_delete(slot, e::ROOT_DEPTH as u64);
                            Err(easy_svc::errno::EINVAL)
                        } else {
                            return session::Action::ReplyCaps(session::Reply::ok(0), [slot, 0, 0], 1);
                        }
                    }
                }
            },
            _ => Err(easy_svc::errno::ENOSYS),
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        // cap[2] = IF_INIT_CTL endpoint (root-task IRQ issue); device MMIO
        // Frames follow at cap[3..].
        let irq_control = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || rep == 0 { e::console_write(b"[platform] missing caps\n"); e::exit(1); }
        let mut inv = Inventory::new();
        let mut frames = [0u64; platform::MAX_DEVICES];
        let mut nframes = 0usize;
        for i in 0..32 {
            let mut buf = [0u8; 128];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"PLATFORM_DEVS=") {
                let mut k = 0usize;
                let mut did: u32 = 0; let mut off: u32 = 0; let mut part = 0;
                while k <= rest.len() {
                    let c = if k < rest.len() { rest[k] } else { b',' };
                    if c == b':' { part = 1; }
                    else if c == b',' {
                        if did != 0 {
                            let cap = startup::cap_slot(3 + inv.len()).unwrap_or(0);
                            if cap != 0 && inv.add(did as u8, off) {
                                frames[nframes] = cap; nframes += 1;
                            }
                        }
                        did = 0; off = 0; part = 0;
                    } else if c.is_ascii_digit() {
                        if part == 0 { did = did * 10 + (c - b'0') as u32; }
                        else { off = off * 10 + (c - b'0') as u32; }
                    }
                    k += 1;
                }
                break;
            }
        }
        // Satisfy the inventory-order frame lookup.
        session::serve(ep, rep, PlatformSrv { inv, frames, nframes, irq_control })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[platform] panic\n");
    e::exit(127)
}
