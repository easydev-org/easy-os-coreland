//! vfsd — the shared VFS daemon (ring 3).
//!
//! Serves the FsSession protocol (`easy_svc::fsd::FsSession`) on top of
//! [`vfsd::Overlay`]: a writable copy-on-write overlay whose lower backend is
//! a lower filesystem server (fs-image / fs-minix / fs-sqfs) reached through
//! IPC.
//!
//! Startup caps:
//!   cap[0] = request endpoint (clients)
//!   cap[1] = Reply object
//!   cap[2] = lower fs request endpoint (0 = in-memory overlay only)
//!   cap[3] = lower fs Reply object
//!   cap[4] = a 2 MiB frame mapped at `SHM_VA` in BOTH vfsd and the lower
//!            server (shared session data frame for forwarded requests; large
//!            enough to forward a full client read per IPC, issue #21)
//!   cap[5..7] = two 2 MiB Frames: 4 MiB overlay data arena (mapped
//!               contiguously at ARENA_VA)
//!   cap[7] = a 2 MiB frame: overlay path storage (issue #16)

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::fs::Lower;
use easy_svc::{fs, fsd, session, startup, Request, Server};

/// Shared session Frame VA (cap[4]): a 2 MiB Frame (seL4's largest RAM Frame
/// size below 1 GiB; issue #21: a 4 KiB frame forced every lower read into
/// 3840-byte chunks). 2 MiB aligned so Page_Map can map it directly.
#[cfg(target_arch = "riscv64")]
const SHM_VA: u64 = 0x3D_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const SHM_VA: u64 = 0x7000_0000_0000;
/// Size of the shared session Frame (cap[4]); the path header (`SESS_HDR`)
/// lives at its start, so a single forwarded request can carry at most
/// `SHM_LEN - SESS_HDR` data bytes (the frame must never be overrun).
const SHM_LEN: usize = 2 << 20;
const SHM_DATA_MAX: usize = SHM_LEN - fs::SESS_HDR;
#[cfg(target_arch = "riscv64")]
const ARENA_VA: u64 = 0x3D_9000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ARENA_VA: u64 = 0x7000_1000_0000;
const ARENA_FRAME_BYTES: u64 = 2 << 20;
const ARENA_FRAMES: usize = 2;
const ARENA_LEN: usize = 4 << 20;
#[cfg(target_arch = "riscv64")]
const PATHS_VA: u64 = 0x3D_A000_0000;
#[cfg(not(target_arch = "riscv64"))]
const PATHS_VA: u64 = 0x7000_2000_0000;
/// Path storage: one 2 MiB Frame (issue #16: a real desktop needs >10 KiB of
/// paths; 4 KiB was too small). Mapped at PATHS_VA.
const PATHS_LEN: usize = 2 << 20;

/// Lower filesystem reached by IPC to a lower fs server.
struct IpcLower { ep: u64, #[allow(dead_code)] rep: u64, shm: *mut u8, shm_cap: u64 }

// The IpcLower above needs the reply word from the Call; easyrt's Call puts
// the reply into this thread's IPC buffer (read with ipc_get_msg). Rebuild a
// minimal version matching that behaviour.
unsafe fn put_path(frame: *mut u8, path: &[u8]) {
    let copy = core::cmp::min(path.len(), fs::SESS_HDR - 1);
    core::ptr::copy_nonoverlapping(path.as_ptr(), frame, copy);
    *frame.add(copy) = 0;
}

/// One FsSession Call to the lower fs server. The data Frame is transferred as
/// an seL4 extra capability (its CPtr in vfsd's CSpace); the lower server maps
/// it into its own VSpace and uses its own VA. The two mappings refer to the
/// same physical pages, so replies are read back through `frame` (vfsd's VA
/// `SHM_VA`).
unsafe fn ipc_call(ep: u64, op: u32, args: [u64; 4], _frame: *mut u8, frame_len: usize, frame_cap: u64) -> u64 {
    let mut base = args;
    base[2] = frame_len as u64;
    let info = e::mi_new(op as u64, 0, 1, 4);
    // Configure our receive slot in case the reply carries a capability.
    e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
    e::call(ep, info, &base, &[frame_cap]);
    let mut out = [0u64; 4];
    let _ = e::ipc_get_msg(&mut out);
    out[0]
}

fn check(r: u64) -> Result<u64, u32> {
    if r & (1 << 63) != 0 { Err((r & 0xffff_ffff) as u32) } else { Ok(r) }
}

impl Lower for IpcLower {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        unsafe {
            put_path(self.shm, path);
            let r = check(ipc_call(self.ep, fs::OP_STAT, [0; 4], self.shm, fs::SESS_HDR, self.shm_cap))?;
            Ok(fs::decode_stat(r))
        }
    }
    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        // Forward in chunks that fit the 4 KiB shared session Frame
        // (SESS_HDR + data), looping until `out` is full or EOF.
        let mut done = 0usize;
        while done < out.len() {
            let want = core::cmp::min(out.len() - done, SHM_DATA_MAX);
            unsafe {
                let frame = self.shm;
                put_path(frame, path);
                let r = check(ipc_call(self.ep, fs::OP_READ_AT,
                    [want as u64, (off + done) as u64, 0, 0], frame, fs::SESS_HDR + want, self.shm_cap))?;
                let got = core::cmp::min(r as usize, want);
                core::ptr::copy_nonoverlapping(frame.add(fs::SESS_HDR), out.as_mut_ptr().add(done), got);
                done += got;
                if got < want { break; }
            }
        }
        Ok(done)
    }
    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        unsafe {
            let frame = self.shm;
            put_path(frame, path);
            let n = core::cmp::min(out.len(), SHM_DATA_MAX);
            let r = check(ipc_call(self.ep, fs::OP_READLINK, [n as u64, 0, 0, 0], frame, fs::SESS_HDR + n, self.shm_cap))?;
            let got = core::cmp::min(r as usize, out.len());
            core::ptr::copy_nonoverlapping(frame.add(fs::SESS_HDR), out.as_mut_ptr(), got);
            Ok(got)
        }
    }
    fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
        // Forward in chunks that fit the shared session Frame.
        let mut done = 0usize;
        while done < data.len() {
            let want = core::cmp::min(data.len() - done, SHM_DATA_MAX);
            unsafe {
                let frame = self.shm;
                put_path(frame, path);
                core::ptr::copy_nonoverlapping(data.as_ptr().add(done), frame.add(fs::SESS_HDR), want);
                let w = check(ipc_call(self.ep, fs::OP_WRITE,
                    [want as u64, (off + done) as u64, 0, 0], frame, fs::SESS_HDR + want, self.shm_cap))? as usize;
                let w = core::cmp::min(w, want);
                done += w;
                if w < want { break; }
            }
        }
        Ok(done)
    }
    fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
        unsafe {
            put_path(self.shm, path);
            check(ipc_call(self.ep, fs::OP_TRUNCATE, [len as u64, 0, 0, 0], self.shm, fs::SESS_HDR, self.shm_cap))?;
            Ok(())
        }
    }
    fn set_mtime(&mut self, _path: &[u8], _ns: u64) -> Result<(), u32> {
        // The lower fs does not expose mtime setting over FsSession; treat as
        // best-effort (persistence only needs the bytes written).
        Ok(())
    }
    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        // Forward in chunks that fit the 4 KiB shared session Frame.
        let mut done = 0usize;
        while done < out.len() {
            let want = core::cmp::min(out.len() - done, SHM_DATA_MAX);
            unsafe {
                let frame = self.shm;
                put_path(frame, path);
                let r = check(ipc_call(self.ep, fs::OP_READDIR, [want as u64, 0, 0, 0], frame, fs::SESS_HDR + want, self.shm_cap))?;
                let got = core::cmp::min(r as usize, want);
                core::ptr::copy_nonoverlapping(frame.add(fs::SESS_HDR), out.as_mut_ptr().add(done), got);
                done += got;
                if got < want { break; }
            }
        }
        Ok(done)
    }
}

struct VfsSrv {
    ov: vfsd::Overlay<IpcLower>,
    sess: fsd::FsSession,
}

impl Server for VfsSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let len = req.word(2) as usize;
        let rep = unsafe { self.sess.handle_frame(&mut self.ov, &req, len) };
        session::Action::Reply(rep)
    }
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply = startup::cap_slot(1).unwrap_or(0);
        let lower_ep = startup::cap_slot(2).unwrap_or(0);
        // Startup caps after the lower fs endpoint: shm Frame, ARENA_FRAMES
        // arena Frames, paths Frame (no duplicate own_reply: P3-3 audit).
        let shm_cap = startup::cap_slot(3).unwrap_or(0);
        // Map the shared frame (2 MiB) at SHM_VA; `frame_map` creates the
        // intermediate page tables as needed on all three architectures.
        let paths_cap = startup::cap_slot(4 + ARENA_FRAMES).unwrap_or(0);
        if ep == 0 || reply == 0 || paths_cap == 0 {
            e::console_write(b"[vfsd] missing caps\n");
            e::exit(1);
        }
        for i in 0..ARENA_FRAMES {
            let arena_cap = startup::cap_slot(4 + i).unwrap_or(0);
            if arena_cap == 0 {
                e::console_write(b"[vfsd] missing arena cap\n");
                e::exit(1);
            }
            let va = ARENA_VA + (i as u64) * ARENA_FRAME_BYTES;
            if easy_svc::caps::frame_map(arena_cap, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                e::console_write(b"[vfsd] arena map failed\n");
                e::exit(1);
            }
        }
        let _ = easy_svc::caps::frame_map(paths_cap, e::SELF_VSPACE, PATHS_VA, e::CAP_READ_WRITE, 0);
        if shm_cap != 0 {
            let _ = easy_svc::caps::frame_map(shm_cap, e::SELF_VSPACE, SHM_VA, e::CAP_READ_WRITE, 0);
        }
        let arena = core::slice::from_raw_parts_mut(ARENA_VA as *mut u8, ARENA_LEN);
        let paths = core::slice::from_raw_parts_mut(PATHS_VA as *mut u8, PATHS_LEN);
        let shm = if shm_cap != 0 { SHM_VA as *mut u8 } else { core::ptr::null_mut() };
        let lower = IpcLower { ep: lower_ep, rep: 0, shm, shm_cap };
        let mut ov = vfsd::Overlay::new(lower, arena, paths);
        // Boot-time overlay restore (POSIX gap 10.2): if the lower persistent
        // filesystem has a saved overlay at /var/lib/easyos/upper.img, replay
        // it into this fresh overlay so writes survive a reboot.
        {
            let mut scratch = [0u8; 64 * 1024];
            let mut lower_probe = IpcLower { ep: lower_ep, rep: 0, shm, shm_cap };
            if lower_probe.stat(easy_svc::fs::persist::UPPER_PATH).is_ok() {
                match ov.restore_from_lower(easy_svc::fs::persist::UPPER_PATH, &mut scratch) {
                    Ok(n) => {
                        e::console_write(b"[vfsd] restored overlay entries=");
                        let mut b = [0u8; 20]; let mut m = 0usize; let mut v = n as u64;
                        if v == 0 { b[0] = b'0'; m = 1; }
                        while v > 0 { b[m] = b'0' + (v % 10) as u8; m += 1; v /= 10; }
                        while m > 0 { m -= 1; e::console_put(b[m]); }
                        e::console_write(b"\n");
                    }
                    Err(_) => e::console_write(b"[vfsd] overlay restore failed\n"),
                }
            }
        }
        let srv = VfsSrv { ov, sess: fsd::FsSession::new() };
        let _ = shm;
        session::serve(ep, reply, srv)
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[vfsd] panic\n");
    e::exit(127)
}
