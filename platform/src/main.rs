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
mod acpi;

use easyrt as e;
use easy_svc::{session, startup, Request, Server};
use platform::{Inventory, OP_ACPI_FIND, OP_ACPI_READ, OP_ACPI_RSDP, OP_DEVICE_BY_ID,
               OP_DEVICE_COUNT, OP_INFO, OP_IRQ_ISSUE, OP_LIST, OP_PCI_ENUM, OP_PCI_READ,
               OP_POWER_OFF, OP_RESET};
use acpi::AcpiState;

/// Fixed VA where the platform service maps the PCI ECAM config-space Frame
/// (one 4 KiB page covering the first 256 PCI buses x 32 dev x 8 func would be
/// 1 GiB; the x86 microvm exposes a 256 MiB ECAM window at 0xe000_0000, so the
/// service maps the 2 MiB-aligned window as needed via the device untyped).
#[cfg(target_arch = "riscv64")]
const ECAM_VA: u64 = 0x3E_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ECAM_VA: u64 = 0x7100_0000_0000;

struct PlatformSrv {
    inv: Inventory,
    /// Startup cap slots for the device frames (indexed like the inventory).
    frames: [u64; platform::MAX_DEVICES],
    nframes: usize,
    /// seL4 IRQControl capability (delegated by init; slot 3).
    irq_control: u64,
    /// PCI ECAM config-space base VA (0 = no ECAM).
    ecam_va: u64,
    /// Size in bytes of the mapped ECAM window (0 = none).
    ecam_len: u64,
    /// ACPI table / power-management state (issue #19).
    acpi: AcpiState,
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
            OP_PCI_READ => {
                let (addr, reg) = platform::decode_pci_word(req.word(0));
                let width = req.word(1) as u8;
                if self.ecam_va == 0 || !platform::pci_access_ok(reg, width) {
                    Err(easy_svc::errno::EINVAL)
                } else {
                    let off = platform::ecam_offset(addr, reg);
                    if off + width as u64 > self.ecam_len {
                        Err(easy_svc::errno::EINVAL)
                    } else {
                        let p = (self.ecam_va + off) as *const u8;
                        let v: u32 = unsafe {
                            match width {
                                1 => core::ptr::read_volatile(p) as u32,
                                2 => core::ptr::read_volatile(p as *const u16) as u32,
                                _ => core::ptr::read_volatile(p as *const u32),
                            }
                        };
                        Ok(v as u64)
                    }
                }
            }
            OP_PCI_ENUM => {
                if self.ecam_va == 0 { Err(easy_svc::errno::ENOSYS) } else {
                    let (addr, _) = platform::decode_pci_word(req.word(0));
                    let off = platform::ecam_offset(addr, 0);
                    if off + 4 > self.ecam_len { Err(easy_svc::errno::EINVAL) } else {
                        let d0 = unsafe { core::ptr::read_volatile((self.ecam_va + off) as *const u32) };
                        match platform::decode_vendor_device(d0) {
                            Some(v) => Ok(v as u64),
                            None => Err(easy_svc::errno::ENOENT),
                        }
                    }
                }
            }
            OP_ACPI_RSDP => Ok(self.acpi.rsdp_pa),
            OP_ACPI_FIND => unsafe {
                let mut sig = [0u8; 4];
                let w = req.word(0);
                sig[0] = w as u8; sig[1] = (w >> 8) as u8; sig[2] = (w >> 16) as u8; sig[3] = (w >> 24) as u8;
                match self.acpi.find_table(&sig) {
                    Some(pa) => Ok(pa),
                    None => Err(easy_svc::errno::ENOENT),
                }
            },
            OP_ACPI_READ => unsafe {
                let pa = req.word(0);
                let off = req.word(1);
                let width = req.word(2) as u8;
                if width != 1 && width != 2 && width != 4 { Err(easy_svc::errno::EINVAL) }
                else if off >= 0x1000 { Err(easy_svc::errno::EINVAL) }
                else { self.acpi.read(pa + off, width).map(|v| v as u64) }
            },
            OP_POWER_OFF => unsafe {
                // On success the machine powers off and the reply never
                // arrives; an Err is returned when no sleep register exists.
                match self.acpi.power_off() {
                    Ok(()) => return session::Action::Stop,
                    Err(e) => Err(e),
                }
            },
            OP_RESET => unsafe {
                match self.acpi.reset() {
                    Ok(()) => return session::Action::Stop,
                    Err(e) => Err(e),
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
        // Optional PCI ECAM window: startup env `ECAM_BASE=<pa>` plus one
        // device Frame cap at startup slot `3 + nframes` (a 4 KiB ECAM config
        // page from the device untyped covering ECAM_BASE, mapped here; for
        // buses beyond the first page the caller uses OP_PCI_READ offsets
        // within the mapped window). Absent on platforms without ECAM.
        let mut ecam_va = 0u64;
        let mut ecam_len = 0u64;
        let mut have_ecam = false;
        for i in 0..32 {
            let mut buf = [0u8; 64];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"ECAM_BASE=") {
                have_ecam = rest.iter().any(|c| c.is_ascii_digit());
            }
        }
        let mut next_cap = 3 + nframes as u64;
        if have_ecam {
            let cap = startup::cap_slot(next_cap as usize).unwrap_or(0);
            next_cap += 1;
            if cap != 0 && e::debug_cap_identify(cap) == 1 {
                if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, ECAM_VA, e::CAP_READ_WRITE, 0).is_ok() {
                    ecam_va = ECAM_VA;
                    ecam_len = 4096;
                }
            }
        }
        // ACPI discovery + power management (issue #19): init grants the
        // ACPI table pages (4 x 4 KiB Frames) and the GED register page
        // (1 Frame) after the ECAM frame, and passes their physical addresses
        // through ACPI_* env vars. Map the table block read-only at ACPI_VA
        // and the GED page read/write at GED_VA.
        let mut acpi = AcpiState::empty();
        let mut acpi_table_base = 0u64;
        let mut acpi_table_pages = acpi::ACPI_PAGES as u64;
        let mut acpi_ged_base = 0u64;
        let mut acpi_root_pa = 0u64;
        for i in 0..32 {
            let mut buf = [0u8; 96];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"ACPI_RSDP_PA=") {
                acpi.rsdp_pa = acpi::parse_hex(rest);
            } else if let Some(rest) = buf[..n].strip_prefix(b"ACPI_ROOT_PA=") {
                acpi_root_pa = acpi::parse_hex(rest);
            } else if let Some(rest) = buf[..n].strip_prefix(b"ACPI_TABLE_BASE=") {
                acpi_table_base = acpi::parse_hex(rest);
            } else if let Some(rest) = buf[..n].strip_prefix(b"ACPI_TABLE_PAGES=") {
                let p = acpi::parse_hex(rest);
                if p > 0 && p <= 8 { acpi_table_pages = p; }
            } else if let Some(rest) = buf[..n].strip_prefix(b"ACPI_GED_BASE=") {
                acpi_ged_base = acpi::parse_hex(rest);
            }
        }
        acpi.root_pa = acpi_root_pa;
        if acpi_table_base != 0 {
            // Map exactly the pages init granted (ACPI_TABLE_PAGES); the
            // window base and count are passed explicitly so map_va() and the
            // Page_Map loop always agree with init's grant (issue #23).
            let mut mapped = 0u64;
            for p in 0..acpi_table_pages {
                let cap = startup::cap_slot(next_cap as usize).unwrap_or(0);
                next_cap += 1;
                if cap == 0 || e::debug_cap_identify(cap) != 1 { continue; }
                let va = acpi::ACPI_VA + p * 0x1000;
                if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, va, e::CAP_READ, 0).is_ok() {
                    mapped += 1;
                }
            }
            if mapped != 0 {
                acpi.table_base = acpi_table_base;
                acpi.table_pages = acpi_table_pages;
            }
        }
        if acpi_ged_base != 0 {
            let cap = startup::cap_slot(next_cap as usize).unwrap_or(0);
            next_cap += 1;
            if cap != 0 && e::debug_cap_identify(cap) == 1 {
                if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, acpi::GED_VA, e::CAP_READ_WRITE, 0).is_ok() {
                    acpi.ged_base = acpi_ged_base;
                }
            }
        }
        if acpi.table_base != 0 { acpi.parse_fadt(); }
        // Satisfy the inventory-order frame lookup.
        session::serve(ep, rep, PlatformSrv { inv, frames, nframes, irq_control, ecam_va, ecam_len, acpi })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[platform] panic\n");
    e::exit(127)
}
