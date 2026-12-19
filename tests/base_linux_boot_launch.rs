//! base_linux_boot_launch.rs — boot the REAL easyos `init_rs` + `/etc/manifest`
//! system NATIVELY on Linux. This is the direction-2 capstone: the actual
//! init/manifest boot path running as Linux processes, not a component test.
//!
//! It plays the role bootinit plays on the microkernel: builds a manifest region,
//! mints init's fs-open + ctl endpoints, spawns the REAL init_rs SUSPENDED, grants
//! it those caps (SCM_RIGHTS), then releases it. init reads /etc/manifest, spawns
//! the declared services (inline ELF), wires their named sessions (provides/wants),
//! and starts them; the client's call to the provider completes.
//!
//! The harness asserts on the emit tags (init EF01/EF02/EF07/EF08 + echoed
//! 7162/7174). This launcher just drives the boot and exits.

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

include!("bl_init_img.rs");     // const INIT_IMG: &[u8]  (the real init_rs)
include!("bl_manifest_img.rs"); // const MANIFEST: &[u8]  (/etc/manifest, inline ELFs)

fn main() -> ! {
    e::console_write(b"[baselinux] boot the REAL init + /etc/manifest natively\n");

    // 1) Manifest region: a REGION holding the manifest bytes, named "manifest-region".
    let pages = ((MANIFEST.len() + 4095) / 4096) as u64;
    let mreg = match e::region_create_scatter(pages) {
        Some(r) => r, None => { e::log(0xA0_00F1); e::exit(1) }
    };
    if let Some(va) = e::region_map(mreg) {
        e::slice_at_mut(va, MANIFEST.len()).copy_from_slice(MANIFEST);
    }
    let _ = e::cap_mint_at(mreg, 0, e::named_slot(b"manifest-region"), e::CAP_READ | e::CAP_WRITE, 0);

    // 2) init's fs-open + ctl endpoints (init hard-requires fs-open).
    let fs_open = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(0xA0_00F2); e::exit(1) } };
    let ctl = match e::create_endpoint(0x0f) { Some(s) => s, None => { e::log(0xA0_00F2); e::exit(1) } };

    // 3) Spawn the REAL init SUSPENDED, grant its boot caps, then start it.
    let init_tid = match linux::spawn_suspended(INIT_IMG) {
        Some(t) => t, None => { e::log(0xA0_00F3); e::exit(1) }
    };
    let _ = linux::grant_hash(init_tid, mreg, e::name_hash(b"manifest-region"), 0);
    let _ = linux::grant_hash(init_tid, fs_open, e::name_hash(b"fs-open"), 0);
    let _ = linux::grant_hash(init_tid, ctl, e::name_hash(b"init-ctl"), 0);
    if !linux::release_child(init_tid) { e::log(0xA0_00F4); e::exit(1) }

    // 4) init is the RESIDENT supervisor; it spawns + routes the services itself.
    //    Give the whole chain a bounded window to finish, then exit so the harness
    //    evaluates the serial log deterministically (init stays alive).
    e::log(0xA0_0060); // BOOT_LAUNCHER_DONE
    // Give the whole chain a generous window to finish (spawns + named routing +
    // one RPC round-trip). 1 tick == 1 ms in base-linux.
    e::sleep(20000);
    e::exit(0);
}

e::easy_entry!(main);
