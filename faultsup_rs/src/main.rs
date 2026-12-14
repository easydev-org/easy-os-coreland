// fault-supervisor (safe Rust): a fault-endpoint supervisor server (seL4-style).
// It spawns a child, registers itself as the child's fault supervisor via a
// Notification, then handles delegated faults:
//   * 1st fault at FIXED_ADDR: map a fresh shared page there, resume the child;
//   * 2nd fault at BAD_ADDR: kill the child.
// Proves faults are delegated to a ring-3 policy server instead of being killed
// unconditionally by the kernel, and that a supervisor can both resume (after
// fixing memory, zero-copy) and kill.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use libeasyrt as e;

/// Child ELF image lives in a region the kernel maps into us at this slot.
const CHILD_REGION_SLOT: usize = 1;
const FIXED_ADDR: usize = 0x81_2000_0000;
const BAD_ADDR: usize = 0x81_4000_0000;

#[allow(unsafe_code)] // scoped: only the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! { server_main() }

fn server_main() -> ! {
    e::log(0xF601); // SUP_START

    // Read the child ELF image from the region the kernel gave us: [u64 len][img].
    // The first word of the region is the image length; the image follows.
    let hdr = match e::region_read(CHILD_REGION_SLOT, 8) {
        Some(v) => v,
        None => { e::log(0xF6B0); e::exit(1) }
    };
    let len = e::rd_u64(hdr, 0) as usize;
    let whole = match e::region_read(CHILD_REGION_SLOT, 8 + len) {
        Some(v) => v,
        None => { e::log(0xF6B0); e::exit(1) }
    };
    let img = &whole[8..8 + len];

    // Create the fault Notification and spawn the child.
    let notif = match e::create_notification(0x08) {
        Some(s) => s,
        None => { e::log(0xF6B1); e::exit(1) }
    };
    let child = match e::spawn(img) {
        Some(t) => t,
        None => { e::log(0xF6B2); e::exit(1) }
    };
    if !e::set_supervisor(child, notif) {
        e::log(0xF6B3);
        e::exit(1)
    }
    e::log(0xF602); // SUP_REGISTERED

    // Handle two delegated faults.
    for round in 0..2 {
        e::wait_notify(notif);
        let (addr, rip, err) = match e::fault_info(child) {
            Some(fi) => fi,
            None => { e::log(0xF6B4); e::exit(1) }
        };
        let _ = (rip, err);
        if round == 0 {
            // First fault at FIXED_ADDR: map a page there, then resume.
            if addr != FIXED_ADDR as u64 {
                e::log(0xF6B5);
                e::exit(1)
            }
            let page = match e::create_shared_page(0x07 /* READ|WRITE|GRANT */) {
                Some(s) => s,
                None => { e::log(0xF6B6); e::exit(1) }
            };
            if e::map_into(child, page, FIXED_ADDR as u64).is_none() {
                e::log(0xF6B7);
                e::exit(1)
            }
            if !e::task_resume(child) {
                e::log(0xF6B8);
                e::exit(1)
            }
            e::log(0xF603); // SUP_RESUMED_AFTER_MAP
        } else {
            // Second fault at BAD_ADDR: refuse to map, kill the child.
            if addr != BAD_ADDR as u64 {
                e::log(0xF6B9);
                e::exit(1)
            }
            if !e::task_kill(child) {
                e::log(0xF6BA);
                e::exit(1)
            }
            e::log(0xF604); // SUP_KILLED_BAD
        }
    }
    e::log(0xF6FF); // SUP_DONE
    e::exit(0)
}
