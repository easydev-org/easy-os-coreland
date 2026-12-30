//! poweroff — P6.23 ACPI S5 power-off smoke probe.
//!
//! Prints S5_SMOKE_SENT then asks platform for OP_POWER_OFF (ACPI hw-reduced
//! GED SLP_TYP|SLP_EN). On success the machine powers off (QEMU exits) and
//! the probe never returns; a failure prints POWEROFF_FAIL.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{platform::PlatformClient, startup};

fn main() -> ! {
    unsafe {
        let pslot = startup::cap_slot(2).unwrap_or(0);
        let pl = match PlatformClient::from_slot(pslot) {
            Ok(p) => p,
            Err(_) => { e::console_write(b"[poweroff] FAIL no platform\nPOWEROFF_FAIL\n"); e::exit(1); }
        };
        e::console_write(b"[poweroff] S5_SMOKE_SENT\n");
        match pl.power_off() {
            Ok(()) => e::console_write(b"[poweroff] S5_SMOKE_OK\n"),
            Err(_) => e::console_write(b"[poweroff] FAIL power_off\nPOWEROFF_FAIL\n"),
        }
    }
    e::console_write(b"[poweroff] FAIL still running\nPOWEROFF_FAIL\n");
    e::exit(1)
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[poweroff] panic\nPOWEROFF_FAIL\n");
    e::exit(127)
}
