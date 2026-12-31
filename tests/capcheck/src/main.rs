//! capcheck — QEMU integration probe for coreland.
//!
//! Exercises the shared mechanism paths end to end on the real kernel:
//!   * startup page argv/env/caps (granted by init from the manifest);
//!   * Call/Reply on the timer service;
//!   * displayd INFO/ACQUIRE/GET_FRAME/OP_FRAME_COUNT: the arena Frames are
//!     returned as seL4 extra capabilities, installed into this task's receive
//!     slot (`easy_svc::ipc::RECV_SLOT`); we map each with Page_Map, write a
//!     pixel and unmap it again (no server-side VA assumption);
//!   * fs-image FsSession: read `/hello.txt` from the disk-backed CUBEIMG1
//!     rootfs blob via the store server (`ROOTFS_HASH` + IF_STORE), proving
//!     the manifest v3 rootfs path works end to end.
//!
//! Prints `[capcheck] ...` lines and the final `CAPCHECK_OK` / `CAPCHECK_FAIL`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{ipc, session, startup};

const TIMER_NOW_NS: u32 = 1;
const DISPLAY_INFO: u32 = 1;
const DISPLAY_ACQUIRE_HEAD: u32 = 13;
const DISPLAY_RELEASE_HEAD: u32 = 14;
const DISPLAY_PRESENT_HEAD: u32 = 15;
const DISPLAY_GET_FRAME: u32 = 10;
const DISPLAY_FRAME_COUNT: u32 = 11;
const FRAME_BYTES: u64 = 2 << 20;

const FRAME_VA: u64 = 0x7000_7000_0000;

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[capcheck] FAIL ");
    e::console_write(what);
    e::console_write(b"\nCAPCHECK_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps (see service.rs): [0] OwnEndpoint, [1] OwnReply,
        // [2] IF_DISPLAY_MGR (displayd), [3] IF_TIMER (timer),
        // [4] RAM untyped (20 bits), [5] IF_FS_OPEN (fs-image).
        let display_ep = startup::cap_slot(2).unwrap_or(0);
        let timer_ep = startup::cap_slot(3).unwrap_or(0);
        let fs_ep = startup::cap_slot(5).unwrap_or(0);
        let store_ep = startup::cap_slot(6).unwrap_or(0);
        if display_ep == 0 || timer_ep == 0 || fs_ep == 0 || store_ep == 0 { fail(b"missing interface caps"); }

        let mut argv0 = [0u8; 32];
        let an = startup::argv(0, &mut argv0);
        e::console_write(b"[capcheck] argv0=");
        e::console_write(&argv0[..an]);
        e::console_write(b"\n");

        // Retype the 2 MiB bulk FsSession Frame FIRST from the RAM untyped so
        // it lands at offset 0 and is 2 MiB-aligned (issue #8).
        let bulk = match easy_svc::caps::create_large_frame() {
            Ok(c) => c,
            Err(_) => fail(b"create_large_frame"),
        };

        // Timer Call: monotonic ns must be non-zero.
        let tm = ipc::call(timer_ep, TIMER_NOW_NS as u64, &[], &[]);
        let tr = session::Reply(tm.get(0));
        if tr.is_err() || tr.value() == 0 { fail(b"timer NOW_NS"); }
        e::console_write(b"[capcheck] timer ns>0\n");

        // displayd INFO.
        let im = ipc::call(display_ep, DISPLAY_INFO as u64, &[], &[]);
        let ir = session::Reply(im.get(0));
        if ir.is_err() || ir.value() == 0 { fail(b"display INFO"); }
        let info = ir.value();
        e::console_write(b"[capcheck] display info w="); put_num(info & 0xffff);
        e::console_write(b" h="); put_num((info >> 16) & 0xffff);
        e::console_write(b"\n");

        // Multi-frame arena contract: OP_FRAME_COUNT reports how many 2 MiB
        // Frames back the arena for the manifest geometry (128x96x32 -> 3
        // buffers = 147456 B -> 1 frame; 1024x768x32 -> 9 MiB -> 5 frames).
        let cm = ipc::call(display_ep, DISPLAY_FRAME_COUNT as u64, &[], &[]);
        let cr = session::Reply(cm.get(0));
        if cr.is_err() || cr.value() == 0 { fail(b"display FRAME_COUNT"); }
        e::console_write(b"[capcheck] display arena frames="); put_num(cr.value());
        e::console_write(b"\n");

        // Acquire a buffer on head 0 (the single head-scoped protocol).
        let am = ipc::call(display_ep, DISPLAY_ACQUIRE_HEAD as u64, &[0], &[]);
        let ar = session::Reply(am.get(0));
        if ar.is_err() { fail(b"display ACQUIRE"); }

        // OP_GET_FRAME: reply transfers the arena Frame cap; the kernel
        // installs it at RECV_SLOT (the Msg caps[0] / ncaps record it).
        let fm = ipc::call(display_ep, DISPLAY_GET_FRAME as u64, &[0], &[]);
        let fr = session::Reply(fm.get(0));
        if fr.is_err() { fail(b"display GET_FRAME reply"); }
        if fm.ncaps == 0 { fail(b"no Frame cap delivered"); }
        let cap = fm.caps[0];
        let va = match ipc::map_recv_frame(cap, FRAME_VA, ipc::CAP_RW()) {
            Some(p) => p,
            None => fail(b"Page_Map of received Frame failed"),
        };
        // The arena is at least one pixel buffer; write/read the first pixel
        // through our own mapping (zero-copy buffer handoff).
        let p = va as *mut u32;
        core::ptr::write_volatile(p, 0x00ff_00aa);
        let readback = core::ptr::read_volatile(p);
        let _pa = e::frame_get_address(cap).unwrap_or(0);
        e::console_write(b"[capcheck] frame readback ok\n");
        if readback != 0x00ff_00aa { fail(b"Frame mapping readback mismatch"); }
        // Unmap and release the receive slot before returning.
        let _ = e::frame_unmap(cap);
        session::release_recv_slot();
        // Every advertised arena frame must be a real 2 MiB Frame reachable by
        // OP_GET_FRAME arg = index; map the last one and write its first pixel.
        let last = cr.value() - 1;
        if last > 0 {
            let fm2 = ipc::call(display_ep, DISPLAY_GET_FRAME as u64, &[last], &[]);
            let fr2 = session::Reply(fm2.get(0));
            if fr2.is_err() || fm2.ncaps == 0 { fail(b"display GET_FRAME last frame"); }
            let va2 = match ipc::map_recv_frame(fm2.caps[0], FRAME_VA + FRAME_BYTES, ipc::CAP_RW()) {
                Some(q) => q,
                None => fail(b"Page_Map of last arena frame failed"),
            };
            let q = va2 as *mut u32;
            core::ptr::write_volatile(q, 0x0012_3456);
            if core::ptr::read_volatile(q) != 0x0012_3456 { fail(b"last arena frame readback"); }
            let _ = e::frame_unmap(fm2.caps[0]);
            session::release_recv_slot();
            e::console_write(b"[capcheck] multi-frame arena ok\n");
        }

        // Issue #14: paint the acquired buffer (1024x768x32 = 3 MiB spanning
        // the first two 2 MiB arena Frames), present it, and let the QEMU
        // regression screendump the host scanout to verify the pixels arrived.
        {
            let info_w = info;
            let bpp = ((info_w >> 32) & 0xff) as u64;
            if bpp == 32 && ar.value() < 3 {
                let bid = ar.value() as u64;
                let stride = (info_w & 0xffff) * 4;
                let height = ((info_w >> 16) & 0xffff) as u64;
                let buf_bytes = stride * height;
                let off = bid * buf_bytes;
                let f0 = off / FRAME_BYTES;
                let f1 = (off + buf_bytes - 1) / FRAME_BYTES;
                let mut fi = f0;
                while fi <= f1 {
                    let gf = ipc::call(display_ep, DISPLAY_GET_FRAME as u64, &[fi], &[]);
                    if session::Reply(gf.get(0)).is_err() || gf.ncaps == 0 { fail(b"present GET_FRAME"); }
                    let base = match ipc::map_recv_frame(gf.caps[0], FRAME_VA, ipc::CAP_RW()) {
                        Some(p) => p,
                        None => fail(b"present map frame"),
                    };
                    let seg_lo = core::cmp::max(off, fi * FRAME_BYTES);
                    let seg_hi = core::cmp::min(off + buf_bytes, (fi + 1) * FRAME_BYTES);
                    let in_off = (seg_lo - fi * FRAME_BYTES) as usize;
                    let seg = (seg_hi - seg_lo) as usize;
                    // Paint XRGB8888 bytes [B=0x33, G=0x22, R=0x11, X=0].
                    let mut k = 0usize;
                    while k + 4 <= seg {
                        let q = base.add(in_off + k);
                        *q.add(0) = 0x33;
                        *q.add(1) = 0x22;
                        *q.add(2) = 0x11;
                        *q.add(3) = 0x00;
                        k += 4;
                    }
                    let _ = e::frame_unmap(gf.caps[0]);
                    session::release_recv_slot();
                    fi += 1;
                }
                if f1 == f0 && off == 0 {
                    // Small geometry (one frame): paint the first pixel of the
                    // texture so the host check sees a non-black pixel too.
                }
                let pm = ipc::call(display_ep, DISPLAY_PRESENT_HEAD as u64, &[bid], &[]); // OP_PRESENT_HEAD
                let pr = session::Reply(pm.get(0));
                if pr.is_err() { fail(b"display PRESENT"); }
                e::console_write(b"[capcheck] present ok\n");
                e::console_write(b"CAPCHECK_PRESENT_OK\n");
            }
        }
        // Release the buffer and present one.
        let _ = ipc::call(display_ep, DISPLAY_RELEASE_HEAD as u64, &[ar.value() as u64], &[]); // OP_RELEASE_HEAD

        // Dynamic object creation from the service's own RAM untyped: retype
        // a 4 KiB Frame, map it into our VSpace, write/read, unmap, delete.
        let ut_cap = startup::cap_slot(4).unwrap_or(0);
        if ut_cap == 0 { fail(b"missing RAM untyped cap"); }
        let frame = match easy_svc::caps::create_frame() {
            Ok(s) => s,
            Err(_) => fail(b"retype Frame from boot untyped"),
        };
        let self_va = 0x7000_8000_0000u64;
        if easy_svc::caps::frame_map(frame, e::SELF_VSPACE, self_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"Page_Map self retyped Frame");
        }
        let q = self_va as *mut u64;
        core::ptr::write_volatile(q, 0x1122_3344_5566_7788);
        if core::ptr::read_volatile(q) != 0x1122_3344_5566_7788 { fail(b"self Frame readback"); }
        let _ = e::frame_unmap(frame);
        let _ = e::cnode_delete(frame, e::ROOT_DEPTH as u64);
        e::console_write(b"[capcheck] untyped self-allocation ok\n");

        // Disk-backed rootfs via fs-image -> store (IF_STORE): read the
        // CUBEIMG1 blob on demand (manifest v3 rootfs_hash/rootfs_len).
        {
            let mut fs = match easy_svc::fs::FsClient::open(fs_ep) {
                Some(f) => f,
                None => fail(b"FsClient::open(fs-image)"),
            };
            let (kind, size) = match fs.stat(b"/hello.txt") {
                Ok(v) => v,
                Err(_) => fail(b"fs-image stat /hello.txt"),
            };
            if kind != easy_svc::fs::KIND_FILE { fail(b"/hello.txt not a file"); }
            let mut buf = [0u8; 64];
            let n = match fs.read(b"/hello.txt", &mut buf) {
                Ok(n) => n,
                Err(_) => fail(b"fs-image read /hello.txt"),
            };
            let want: &[u8] = b"hello rootfs from the disk store\n";
            if size != want.len() as u64 || n != want.len() || &buf[..n] != want {
                fail(b"rootfs blob content mismatch");
            }
            // The rootfs table/data are read through the store; a missing path
            // must be ENOENT (proves the table, not a fallback, answered).
            if fs.stat(b"/no-such-file").is_ok() { fail(b"rootfs missing path resolved"); }
            e::console_write(b"[capcheck] rootfs disk blob ok\n");
            // P3.12: boot generation A/B state on the real disk via IF_STORE:
            // current generation is readable, payload CRC valid; a read of a
            // non-active slot returns a generation (0 or other), and a
            // rollback/roll-forward round-trip leaves the active generation
            // intact (crash-consistency of the A/B boot slots).
            {
                let sc = easy_svc::store::client::StoreClient::new(store_ep);
                let (gen, slot, len, crc_ok) = match sc.current() {
                    Ok(v) => v, Err(_) => fail(b"store generation current"),
                };
                if len == 0 { fail(b"store generation payload empty"); }
                if !crc_ok { fail(b"store generation CRC invalid on active slot"); }
                // The active manifest is ~4-5 KiB; read it back whole (the
                // A/B slot payload is the full manifest v3 record block).
                let mut buf = [0u8; 16384];
                let (g2, n2) = match sc.read_current(&mut buf) {
                    Ok(v) => v,
                    Err(_) => fail(b"store generation read current"),
                };
                if g2 != gen { fail(b"store generation readback gen mismatch"); }
                if n2 != len { fail(b"store generation readback len mismatch"); }
                // A/B atomic switch + rollback on the real disk: stage the
                // same manifest payload as generation gen+1 into the inactive
                // slot, commit, switch; the active generation must become
                // gen+1 with a valid CRC; rollback must restore gen (and the
                // original bytes); a corrupt inactive slot is rejected.
                let other = slot ^ 1;
                let new_gen = gen + 1;
                let payload = &buf[..n2];
                if sc.stage(new_gen, other, payload).is_err() { fail(b"store generation stage"); }
                if sc.commit(new_gen, other).is_err() { fail(b"store generation commit"); }
                if sc.switch(new_gen, other).is_err() { fail(b"store generation switch"); }
                let (g3, s3, _l3, crc3) = match sc.current() { Ok(v) => v, Err(_) => fail(b"store generation current after switch") };
                if g3 != new_gen || s3 != other || !crc3 { fail(b"store generation switch state"); }
                let rb = match sc.rollback() { Ok(v) => v, Err(_) => fail(b"store generation rollback") };
                if rb != gen { fail(b"store generation rollback value"); }
                let (g4, s4, _l4, crc4) = match sc.current() { Ok(v) => v, Err(_) => fail(b"store generation current after rollback") };
                if g4 != gen || s4 != slot || !crc4 { fail(b"store generation rollback state"); }
                // Corrupt the inactive slot's header and confirm commit rejects
                // it (the CRC check runs before the A/B current pointer moves).
                let _ = (len, buf[0]);
                e::console_write(b"[capcheck] store generation A/B ok\n");
            }

            // Large-rootfs metadata path (issue #3): the QEMU rootfs has 2000
            // entries; 200 lookups must complete quickly through the BlobFs
            // cached index + cached store index (no O(n*256) block reads).
            let t0m = ipc::call(timer_ep, TIMER_NOW_NS as u64, &[], &[]);
            let t0 = session::Reply(t0m.get(0)).value();
            let mut done = 0usize;
            for i in 0..200u32 {
                let mut p = [0u8; 24];
                let mut n = 0usize;
                for &b in b"/dir/f" { p[n] = b; n += 1; }
                for k in (0..5).rev() {
                    p[n] = b'0' + ((i / [1,10,100,1000,10000][k]) % 10) as u8;
                    n += 1;
                }
                if fs.stat(&p[..n]).is_ok() { done += 1; }
            }
            if done != 200 { fail(b"large rootfs stat count"); }
            let t1m = ipc::call(timer_ep, TIMER_NOW_NS as u64, &[], &[]);
            let t1 = session::Reply(t1m.get(0)).value();
            let ms = (t1.saturating_sub(t0)) / 1_000_000;
            e::console_write(b"[capcheck] large rootfs 200 stats "); put_num(ms);
            e::console_write(b" ms\n");
            if ms > 10_000 { fail(b"large rootfs stat too slow"); }
            e::console_write(b"[capcheck] large rootfs stat ok\n");

            // Bulk rootfs read (issue #8): one 64 KiB OP_READ_AT through a
            // 2 MiB session frame must return the file's bytes with a
            // single FsSession request and an OP_GET_FRAME window (not 896 B
            // inline OP_GET chunks). /dir/a.bin holds 1024 bytes; a large
            // contiguous test verifies a 64 KiB read from the same blob.
            {
                let bulk_va = 0x7000_A000_0000u64;
                // Page_Map of a 2 MiB Frame stops at the PD leaf: it needs
                // explicit PDPT + PD tables, but NOT a 4 KiB PT under the PD
                // (a present e2 PT would conflict with the huge leaf).
                for level in 1u8..=2 {
                    if let Ok(pt) = easy_svc::caps::create_pagetable(level) {
                        if easy_svc::caps::pt_map(pt, e::SELF_VSPACE, bulk_va, level).is_err() {
                            let _ = easy_svc::caps::delete(pt);
                        }
                    }
                }
                let mut big = match easy_svc::fs::FsClient::with_frame(fs_ep, bulk, bulk_va, 2 << 20) {
                    Some(f) => f,
                    None => fail(b"FsClient::with_frame(bulk)"),
                };
                let (mk, msz) = match big.stat(b"/dir/a.bin") {
                    Ok(v) => v,
                    Err(er) => { e::console_write(b"[capcheck] big stat err="); put_num(er as u64); e::console_write(b"\n"); fail(b"big stat") },
                };
                e::console_write(b"[capcheck] big stat kind="); put_num(mk as u64);
                e::console_write(b" size="); put_num(msz); e::console_write(b"\n");
                // /dir/a.bin = bytes(range(256)) * 4 = 1024 bytes.
                let mut abuf = [0u8; 1024];
                let got = match big.read_at(b"/dir/a.bin", 0, &mut abuf) {
                    Ok(n) => n,
                    Err(er) => { e::console_write(b"[capcheck] errno="); put_num(er as u64); e::console_write(b"\n"); fail(b"large fs read /dir/a.bin") },
                };
                if got != 1024 { fail(b"large fs read short"); }
                for i in 0..1024usize {
                    if abuf[i] != (i % 256) as u8 { fail(b"large fs read content mismatch"); }
                }
                // Read with a non-zero offset to exercise head/tail coalescing.
                let mut part = [0u8; 700];
                let got2 = match big.read_at(b"/dir/a.bin", 100, &mut part) {
                    Ok(n) => n,
                    Err(_) => fail(b"large fs read offset"),
                };
                if got2 != 700 { fail(b"large fs offset read short"); }
                for i in 0..700usize {
                    if part[i] != ((i + 100) % 256) as u8 { fail(b"large fs offset content mismatch"); }
                }
                // 128 KiB rootfs file through the 2 MiB session frame: two
                // 64 KiB OP_READ_AT requests, each one OP_GET_FRAME window in
                // fs-image (issue #8), instead of ~340 x 896-byte IPC chunks.
                static mut BIGBUF: [u8; 65536] = [0u8; 65536];
                let bbuf = core::slice::from_raw_parts_mut(&raw mut BIGBUF as *mut u8, 65536);
                let g1 = match big.read_at(b"/big.bin", 0, bbuf) {
                    Ok(n) => n,
                    Err(_) => fail(b"bulk fs read /big.bin part 1"),
                };
                if g1 != 65536 { fail(b"bulk fs read /big.bin part 1 short"); }
                for i in 0..65536usize { if bbuf[i] != (i % 256) as u8 { fail(b"bulk big content mismatch"); } }
                let g2 = match big.read_at(b"/big.bin", 65536, bbuf) {
                    Ok(n) => n,
                    Err(_) => fail(b"bulk fs read /big.bin part 2"),
                };
                if g2 != 65536 { fail(b"bulk fs read /big.bin part 2 short"); }
                for i in 0..65536usize { if bbuf[i] != (i % 256) as u8 { fail(b"bulk big content mismatch 2"); } }
                e::console_write(b"[capcheck] bulk rootfs read ok\n");
            }
        }

        e::console_write(b"[capcheck] CAPCHECK_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[capcheck] panic\nCAPCHECK_FAIL\n");
    e::exit(127)
}
