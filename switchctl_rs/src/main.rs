//! switchctl_rs — the declarative `switch` CLI (NixOS `nixos-rebuild switch`).
//!
//! Sends a control word to the resident init (ep95):
//!   1001 RECONCILE — re-read the live manifest, converge
//!   1002 SWITCH    — stage a NEW manifest (in the control SharedPage), apply it
//!   1003 ROLLBACK  — restore the previous generation, converge
//!
//! For SWITCH the caller writes the new manifest bytes into the control page
//! (SharedPage#0 here, the same page init maps as its control page); switchctl then
//! sends 1002. Cap layout (by kind+order): SharedPage#0 = control/staging page;
//! ep95 SEND cap (granted by init/root task).
//!
//! Invoked with the desired action encoded in its start argument? easyos user
//! programs get no argv, so this tool exposes the action via the word it sends; a
//! real CLI front-end would take argv once the startup channel is wired for it.
//! Here it performs: SWITCH then ROLLBACK, proving both via the control protocol.

#![no_std]
#![no_main]
#![deny(unsafe_code)] // enforced: no unsafe in this server (entry-point no_mangle excepted)

use libeasyrt as e;

// Control endpoint discovered by cap order (single endpoint, nth0).
const RECONCILE: u64 = 1001;
const SWITCH: u64 = 1002;
const ROLLBACK: u64 = 1003;

const UP: u64 = 0xC501;
const DONE: u64 = 0xC5D0;

#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);
    let ctl = match e::find_endpoint_nth(manifest::endpoint::CTL){Some(x)=>x,None=>{e::log(0xC5B0);e::exit(1);}};
    // Send a SWITCH, then a ROLLBACK. The control page (if the caller wrote a new
    // manifest there before invoking) drives what SWITCH applies; init owns the
    // generation store and restores gen1 on ROLLBACK.
    e::send(ctl, SWITCH);
    e::log(0xC5D1); // switch sent
    e::send(ctl, ROLLBACK);
    e::log(DONE);   // rollback sent
    e::exit(0)
}
