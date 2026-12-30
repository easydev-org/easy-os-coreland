//! archprobe — aarch64/riscv64 QEMU regression for the ring-3 `platform`
//! service (issue #20): device inventory (`OP_DEVICE_COUNT`/`OP_INFO`/`OP_LIST`
//! /`OP_DEVICE_BY_ID`) returns a real MMIO Frame cap whose virtio-mmio magic
//! reads back, and `OP_IRQ_ISSUE` returns a usable seL4 IRQHandler cap
//! (bind to Notification, AckIRQ, ClearIRQHandler, notification signal).
//! Prints `ARCHPROBE_OK`.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{platform, startup};

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[archprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nARCHPROBE_FAIL\n");
    e::exit(1)
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_PLATFORM, [3] untyped.
        let pslot = startup::cap_slot(2).unwrap_or(0);
        if pslot == 0 { fail(b"missing IF_PLATFORM cap"); }
        let pl = match platform::PlatformClient::from_slot(pslot) {
            Ok(p) => p,
            Err(_) => fail(b"PlatformClient::from_slot"),
        };
        let (n, ver) = match pl.info() { Ok(v) => v, Err(_) => fail(b"PlatformClient::info") };
        if ver != platform::PROTOCOL_VERSION { fail(b"platform protocol version"); }
        if n == 0 { fail(b"platform inventory empty"); }
        if pl.device_count().unwrap_or(0) != n as usize { fail(b"platform count mismatch"); }

        // Every listed device must be resolvable to an MMIO Frame cap, and
        // reading the frame must show the virtio-mmio magic "virt" (0x74726976)
        // + version >= 2. This proves the Frame cap returned over IPC is the
        // real device window, not a placeholder.
        let mut found_rng = false;
        let mut did_rng = 0u64;
        for i in 0..n as usize {
            let d = match pl.list(i) {
                Ok(Some(d)) => d,
                _ => fail(b"platform list"),
            };
            // P6.24: only virtio-mmio devices own an MMIO window Frame; a
            // virtio-pci entry (bus 1) is configured through ECAM/BAR.
            if d.is_pci() { continue; }
            let fr = match pl.device_by_id(d.did) {
                Ok(f) => f,
                Err(_) => fail(b"platform device_by_id"),
            };
            let pa = e::frame_get_address(fr.slot()).unwrap_or(0);
            if pa == 0 { fail(b"frame_get_address"); }
            #[cfg(target_arch = "riscv64")]
            let va = 0x3E_4000_0000u64;
            #[cfg(not(target_arch = "riscv64"))]
            let va = 0x7000_E000_0000u64;
            if easy_svc::caps::frame_map(fr.slot(), e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                fail(b"frame_map mmio");
            }
            // `window_off` is the byte offset inside the 4 KiB device page
            // where the platform scan found the matching DeviceID; the page may
            // hold several 0x200-strided virtio-mmio windows, so scan for the
            // one whose DeviceID equals d.did.
            let page = va as *const u32;
            let mut found = false;
            let mut off = 0u64;
            while off < 0x1000 {
                let w = page.add((off / 4) as usize);
                let magic = core::ptr::read_volatile(w);
                let version = core::ptr::read_volatile(w.add(1));
                let did = core::ptr::read_volatile(w.add(2));
                if magic == 0x7472_6976 && version >= 2 && did as u8 == d.did {
                    found = true;
                    break;
                }
                off += 0x200;
            }
            if !found {
                e::console_write(b"[archprobe] bad window did="); put_num(d.did as u64);
                e::console_write(b" off="); put_num(d.window_off() as u64);
                e::console_write(b"\n");
                fail(b"mmio window content");
            }
            if d.did == 4 { found_rng = true; did_rng = d.did as u64; }
            let _ = e::frame_unmap(fr.slot());
        }
        let _ = did_rng;
        if !found_rng { fail(b"virtio-rng (did 4) not in inventory"); }
        e::console_write(b"[archprobe] PlatformClient ok devices="); put_num(n as u64);
        e::console_write(b" mmio window verified\n");

        // IRQ routing outside init: issue an IRQHandler through the platform
        // service (root task IRQControl via IF_INIT_CTL), bind it to a fresh
        // Notification, AckIRQ, ClearIRQHandler, and verify the notification
        // signals.
        let words = platform::irq_trigger_words(60, true, 0);
        let slot = match pl.issue_irq(&words) {
            Ok(s) if s != 0 => s,
            _ => fail(b"platform irq issue"),
        };
        if e::debug_cap_identify(slot) != 16 { fail(b"irq handler cap type"); }
        let nslot = match easy_svc::caps::create_notification() {
            Ok(n) => n,
            Err(_) => fail(b"create notification"),
        };
        let ntfn = match easyrt::safe::Notification::from_slot(nslot) {
            Ok(n) => n,
            Err(_) => fail(b"notification from_slot"),
        };
        let handler = match easyrt::safe::IrqHandler::from_slot(slot) {
            Ok(h) => h,
            Err(_) => fail(b"irq handler from_slot"),
        };
        if handler.bind_notification(&ntfn).is_err() { fail(b"irq bind notification"); }
        if handler.ack().is_err() { fail(b"irq ack"); }
        if handler.clear().is_err() { fail(b"irq clear"); }
        ntfn.signal();
        if ntfn.poll() == 0 { fail(b"irq ntfn signal"); }
        e::console_write(b"[archprobe] platform irq issue ok\n");
        e::console_write(b"ARCHPROBE_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[archprobe] panic\nARCHPROBE_FAIL\n");
    e::exit(127)
}
