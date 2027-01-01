//! Typed client for the coreland `platform` mechanism service
//! (`IF_PLATFORM = 22`, interface kind 22).
//!
//! `platform` owns the discovery of platform devices (virtio-mmio windows
//! found by scanning the boot device untypeds) and serves an inventory over
//! IPC, so drivers no longer hard-code a scan in `init`:
//!
//! ```text
//! OP_DEVICE_COUNT (1) -> device count
//! OP_INFO         (4) -> (devices & 0xffff) | (protocol_version << 16)
//! OP_LIST         (3): word0 = index -> (did | window_off<<16), u64::MAX = none
//! OP_DEVICE_BY_ID (2): word0 = virtio DeviceID -> owned Frame cap (MMIO)
//! ```
//!
//! `PlatformClient::device_by_id` returns an owned
//! [`easyrt::safe::Frame`] capability for the device's MMIO window.
//!
//! ACPI / power management (issue #19):
//!   OP_ACPI_RSDP (8)  -> RSDP physical address (0 = no ACPI)
//!   OP_ACPI_FIND (9): word0 = 4-byte signature (LE u32) -> table PA / ENOENT
//!   OP_ACPI_READ (10): word0 = pa, word1 = offset, word2 = width -> value
//!   OP_POWER_OFF (11) -> ACPI S5 power off (does not return on success)
//!   OP_RESET (12)     -> ACPI reset (does not return on success)

use crate::errno;
use crate::session::Reply;
use easyrt::safe::{Endpoint, Frame, ReceivedCap};

pub const IF_PLATFORM: u16 = 22;
pub const OP_DEVICE_COUNT: u32 = 1;
pub const OP_DEVICE_BY_ID: u32 = 2;
pub const OP_LIST: u32 = 3;
pub const OP_INFO: u32 = 4;
/// Issue an IRQ handler via the platform service (IRQ/MSI routing outside
/// init). See `platform::irq_issue_words` / `irq_trigger_words` for the wire
/// layout; returns the caller's IRQHandler cap slot (x86 receiver slot) or an
/// errno.
pub const OP_IRQ_ISSUE: u32 = 5;
/// Issue an x86 IOPort cap for [first, last] (transferred in the reply).
pub const OP_IOPORT_ISSUE: u32 = 20;
/// PCI hotplug scan -> number of newly appeared functions.
pub const OP_HOTPLUG: u32 = 21;
/// ACPI power-management status word (rsdp/fadt/s5_slp_typ/table pages).
pub const OP_POWER_INFO: u32 = 22;
/// PCI/ECAM configuration-space read (issue #17): word0 = bus<<24 | dev<<16 |
/// func<<8 | reg (0..0xff), word1 = width (1/2/4) -> register value.
pub const OP_PCI_READ: u32 = 6;
/// Probe a PCI function (word0 = bus<<24 | dev<<16 | func<<8) -> config dword 0
/// (vendor | device<<16) or ENOENT when absent.
pub const OP_PCI_ENUM: u32 = 7;
/// ACPI discovery (issue #19): returns the RSDP physical address, or 0 when
/// the platform has no ACPI. The RSDP lives in the legacy BIOS area (seL4
/// `acpi_get_rsdp` scans 0xe0000..0x100000); platform maps the device
/// untyped covering it and scans at 16-byte alignment.
pub const OP_ACPI_RSDP: u32 = 8;
/// Find an ACPI table by 4-byte signature: word0 = signature packed
/// little-endian (`u32::from_le_bytes(*b"FACP")`) -> physical address of the
/// table header (u64), or ENOENT when the table is not present. The table
/// bytes are readable with `OP_ACPI_READ`.
pub const OP_ACPI_FIND: u32 = 9;
/// Read bytes from an ACPI table: word0 = physical address inside a mapped
/// ACPI table page, word1 = byte offset (0..0x1000), word2 = width (1/2/4)
/// -> value. EINVAL when the address is not in a mapped ACPI page.
pub const OP_ACPI_READ: u32 = 10;
/// Power off the machine: platform resolves the FADT sleep-control register
/// (ACPI 5.0 hw-reduced GED or legacy PM1a) and writes SLP_TYP|SLP_EN for S5.
/// Returns ENOENT when no ACPI power-off mechanism is available; otherwise
/// the call does not return (the machine powers off).
pub const OP_POWER_OFF: u32 = 11;
/// Reset the machine: platform writes the FADT reset register (GAS
/// `RESET_REG`/`RESET_VALUE`, e.g. QEMU GED 0xfea00202 = 0x42). Returns ENOENT
/// when ACPI declares no reset register.
pub const OP_RESET: u32 = 12;
/// DMA-domain brokering (issue #18), seL4 IOMMU / IO page-table ABI only:
///   OP_DOMAIN_INFO (13) -> 0 when no IOMMU is present (DMAR absent):
///     drivers fall back to direct physical DMA (existing behaviour);
///     otherwise `(max_domains) | (protocol_version << 16)`.
///   OP_DOMAIN_CREATE (14): word0 = pci_request_id (bus<<8 | dev<<3 | fun),
///     word1 = domain id (1..=max). The broker mints an IOSpace capability
///     with seL4_X86_IOSpace_CapData (domainID, bus/dev/fun) and keeps it
///     (the device's DMA domain); returns the domain handle
///     `(rid << 16) | domain`.
///   OP_DOMAIN_MAP (15): word0 = pci_request_id, word1 = iova (page aligned),
///     word2 = rights (CAP_READ|CAP_WRITE), extra cap = 4 KiB Frame. The
///     broker builds the device's I/O page tables (X86IOPageTable_Map with
///     seL4 object type OT_X86_IO_PAGE_TABLE) and installs the leaf with
///     X86_Page_Map_IO (identity IOVA == frame physical address).
///   OP_DOMAIN_UNMAP (16): word0 = pci_request_id, word1 = iova, extra cap =
///     Frame (removes the leaf via X86_Page_Unmap on the broker's copy).
///   OP_DOMAIN_FAULT (17): last DMA fault record for diagnostics (0 = none).
/// seL4 has no user-space IOMMU fault notification (`vtd_handle_fault` prints
/// and clears fault records in the kernel); this op returns the broker's
/// per-domain fault counter only.
pub const OP_DOMAIN_INFO: u32 = 13;
pub const OP_DOMAIN_CREATE: u32 = 14;
pub const OP_DOMAIN_MAP: u32 = 15;
pub const OP_DOMAIN_UNMAP: u32 = 16;
pub const OP_DOMAIN_FAULT: u32 = 17;
/// Tear down the DMA domain bound to a PCI requester id (zone exit).
pub const OP_DOMAIN_DESTROY: u32 = 19;
pub const PROTOCOL_VERSION: u64 = 1;

/// One discovered platform device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlatformDevice {
    pub did: u8,
    /// Bus attachment code (P6.24 unified device model): 0 = virtio-mmio
    /// (addr = window offset), 1 = virtio-pci (addr = PCI requester id
    /// bus<<8 | dev<<3 | func). Unknown codes are rejected by `decode`.
    pub bus: u8,
    /// Bus-local address (mirrors `platform::Device::addr`).
    pub addr: u32,
}

impl PlatformDevice {
    /// Virtio-mmio window offset (bus 0); 0 for other buses.
    pub fn window_off(&self) -> u32 {
        if self.bus == 0 { self.addr } else { 0 }
    }
    pub fn is_pci(&self) -> bool { self.bus == 1 }
    pub fn decode(w: u64) -> Option<PlatformDevice> {
        if w == u64::MAX { return None; }
        let bus = ((w >> 8) & 0xff) as u8;
        if bus > 1 { return None; }
        Some(PlatformDevice { did: (w & 0xff) as u8, bus, addr: (w >> 16) as u32 })
    }
    pub fn encode(&self) -> u64 {
        self.did as u64 | ((self.bus as u64) << 8) | ((self.addr as u64) << 16)
    }
}

/// Encode an `OP_IRQ_ISSUE` request for x86 IOAPIC:
/// word0 = irq (0-relative), word1 = flags (ioapic<<16 | pin<<8 | level<<1 |
/// polarity), word2 = destination slot (0 = server-allocated, cap returned).
pub const fn irq_issue_words(irq: u16, ioapic: u8, pin: u8, level: u8, polarity: u8,
                            dest_slot: u16) -> [u64; 3] {
    let flags = (ioapic as u64) << 16 | (pin as u64) << 8 | (level as u64) << 1 | (polarity as u64 & 1);
    [irq as u64, flags, dest_slot as u64]
}

/// Encode an `OP_IRQ_ISSUE` request for aarch64/riscv trigger IRQs.
pub const fn irq_trigger_words(irq: u16, trigger: bool, dest_slot: u16) -> [u64; 3] {
    [irq as u64, if trigger { 1 } else { 0 }, dest_slot as u64]
}

/// Typed client over a `platform` request endpoint capability.
pub struct PlatformClient {
    ep: Endpoint,
}

impl PlatformClient {
    /// Wrap the endpoint granted for `IF_PLATFORM`.
    pub fn new(ep: Endpoint) -> PlatformClient { PlatformClient { ep } }

    /// Borrow a platform endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<PlatformClient, u32> {
        Endpoint::borrow_slot(slot).map(PlatformClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        let m = self.ep.call(op as u64, words);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }

    /// Number of discovered devices.
    pub fn device_count(&self) -> Result<usize, u32> {
        self.call(OP_DEVICE_COUNT, &[]).map(|v| v as usize)
    }

    /// Protocol info word: devices | protocol<<16. Returns `(count, version)`.
    pub fn info(&self) -> Result<(u32, u64), u32> {
        self.call(OP_INFO, &[]).map(|v| ((v & 0xffff) as u32, v >> 16))
    }

    /// List device `index`.
    pub fn list(&self, index: usize) -> Result<Option<PlatformDevice>, u32> {
        self.call(OP_LIST, &[index as u64]).map(PlatformDevice::decode)
    }

    /// Issue an IRQ handler through the platform service. `words` is the
    /// 3-word payload from `platform::irq_issue_words` / `irq_trigger_words`.
    /// Returns the raw CPtr of the IRQHandler capability transferred back
    /// (`easy_svc::ipc::RECV_SLOT`), or an errno.
    pub fn issue_irq(&self, words: &[u64; 3]) -> Result<u64, u32> {
        let m = self.ep.call(OP_IRQ_ISSUE as u64, words);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        match m.cap {
            Some(_) => Ok(m.cap_slot().unwrap_or(0)),
            None => Err(errno::EINVAL),
        }
    }

    /// Issue an x86 IOPort capability for [first, last]; the issued cap is
    /// delivered in this client's receive slot (returns its raw slot).
    pub fn ioport_issue(&self, first: u16, last: u16) -> Result<u64, u32> {
        let m = self.ep.call(OP_IOPORT_ISSUE as u64, &[first as u64, last as u64]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        match m.cap {
            Some(_) => Ok(m.cap_slot().unwrap_or(0)),
            None => Err(errno::EINVAL),
        }
    }

    /// Re-scan the PCI bus; returns the number of newly appeared functions.
    pub fn hotplug_scan(&self) -> Result<u64, u32> {
        self.call(OP_HOTPLUG, &[])
    }

    /// ACPI power status: `(rsdp_present, fadt_ok, s5_slp_typ, table_pages)`.
    pub fn power_info(&self) -> Result<(bool, bool, Option<u8>, u64), u32> {
        let w = self.call(OP_POWER_INFO, &[])?;
        let s5 = ((w >> 8) & 0xff) as u8;
        Ok((w & 1 != 0, w & 2 != 0, if s5 == 0 { None } else { Some(s5 - 1) }, (w >> 16) & 0xff))
    }

    /// Read a PCI configuration-space register through the platform service's
    /// ECAM mechanism (issue #17). `bus`/`dev`/`func` select the function,
    /// `reg` is the 8-bit register offset (must fit `reg+width <= 0x1000` and
    /// be naturally aligned), `width` is 1, 2 or 4.
    pub fn pci_read(&self, bus: u8, dev: u8, func: u8, reg: u8, width: u8) -> Result<u32, u32> {
        let w = ((bus as u64) << 24) | ((dev as u64) << 16) | ((func as u64) << 8) | reg as u64;
        self.call(OP_PCI_READ, &[w, width as u64]).map(|v| v as u32)
    }

    /// Enumerate one PCI function: returns its config-space dword 0
    /// (`vendor | device << 16`) or `ENOENT` when no device answers.
    pub fn pci_enum(&self, bus: u8, dev: u8, func: u8) -> Result<u32, u32> {
        let w = ((bus as u64) << 24) | ((dev as u64) << 16) | ((func as u64) << 8);
        self.call(OP_PCI_ENUM, &[w]).map(|v| v as u32)
    }

    /// ACPI RSDP physical address, or 0 when the platform has no ACPI
    /// (issue #19).
    pub fn acpi_rsdp(&self) -> Result<u64, u32> {
        self.call(OP_ACPI_RSDP, &[])
    }

    /// Physical address of the ACPI table header with signature `sig`
    /// (e.g. `*b"FACP"`), or ENOENT.
    pub fn acpi_find(&self, sig: &[u8; 4]) -> Result<u64, u32> {
        let w = u32::from_le_bytes(*sig) as u64;
        self.call(OP_ACPI_FIND, &[w])
    }

    /// Read 1/2/4 bytes at physical address `pa` + `off` inside a mapped ACPI
    /// table page.
    pub fn acpi_read(&self, pa: u64, off: u64, width: u8) -> Result<u32, u32> {
        self.call(OP_ACPI_READ, &[pa, off, width as u64]).map(|v| v as u32)
    }

    /// Power off the machine through the FADT S5 sleep register (does not
    /// return on success).
    pub fn power_off(&self) -> Result<(), u32> {
        self.call(OP_POWER_OFF, &[]).map(|_| ())
    }

    /// Reset the machine through the FADT reset register (does not return on
    /// success).
    pub fn reset(&self) -> Result<(), u32> {
        self.call(OP_RESET, &[]).map(|_| ())
    }

    /// DMA-domain availability (issue #18). Returns `Ok(None)` when no IOMMU
    /// is present (DMAR absent: drivers keep the direct physical DMA path),
    /// or `Ok(Some(max_domains))` when DMA domains are brokered.
    pub fn domain_info(&self) -> Result<Option<u32>, u32> {
        let v = self.call(OP_DOMAIN_INFO, &[])?;
        if v == 0 { Ok(None) } else { Ok(Some((v & 0xffff) as u32)) }
    }

    /// Create (bind) a DMA domain for the PCI device `rid` (bus<<8 | dev<<3 |
    /// fun) with `domain_id`; returns the domain handle `(rid << 16) | domain`.
    pub fn domain_create(&self, rid: u16, domain_id: u16) -> Result<u64, u32> {
        self.call(OP_DOMAIN_CREATE, &[rid as u64, domain_id as u64])
    }

    /// Map a 4 KiB DMA Frame (`frame_slot`, a Frame capability) into the
    /// `rid` device's DMA domain at `iova` with the requested rights
    /// (`CAP_READ` / `CAP_WRITE`).
    pub fn domain_map(&self, rid: u16, iova: u64, rights: u64, frame_slot: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_DOMAIN_MAP as u64,
            &[rid as u64, iova, rights], &[frame_slot]);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(()) }
    }

    /// Remove the DMA mapping at `iova` for `rid`.
    pub fn domain_unmap(&self, rid: u16, iova: u64, frame_slot: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_DOMAIN_UNMAP as u64,
            &[rid as u64, iova], &[frame_slot]);
        let r = Reply(m.word(0));
        if r.is_err() { Err(r.errno()) } else { Ok(()) }
    }

    /// Tear down the DMA domain bound to `rid` (zone exit: the kernel clears
    /// the device's context entry and invalidates the IOTLB when the final
    /// IOSpace cap is deleted).
    pub fn domain_destroy(&self, rid: u16) -> Result<(), u32> {
        self.call(OP_DOMAIN_DESTROY, &[rid as u64]).map(|_| ())
    }

    /// Last DMA-domain fault counter (diagnostics only; seL4 reports IOMMU
    /// faults from the kernel).
    pub fn domain_faults(&self) -> Result<u64, u32> {
        self.call(OP_DOMAIN_FAULT, &[])
    }

    /// Get the owned MMIO Frame cap of the device with virtio `did`.
    pub fn device_by_id(&self, did: u8) -> Result<Frame, u32> {
        let m = self.ep.call(OP_DEVICE_BY_ID as u64, &[did as u64]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        match m.cap {
            Some(ReceivedCap::Frame(f)) => Ok(f),
            _ => Err(errno::ENOENT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_encoding_roundtrip() {
        let d = PlatformDevice { did: 16, bus: 0, addr: 0x200 };
        assert_eq!(d.window_off(), 0x200);
        assert!(!d.is_pci());
        assert_eq!(PlatformDevice::decode(d.encode()), Some(d));
        assert_eq!(PlatformDevice::decode(u64::MAX), None);
        assert_eq!(PlatformDevice::decode(0), Some(PlatformDevice { did: 0, bus: 0, addr: 0 }));
        // P6.24: PCI function entry (bus 1, addr = requester id).
        let p = PlatformDevice { did: 2, bus: 1, addr: 0x20 };
        assert!(p.is_pci());
        assert_eq!(p.window_off(), 0);
        assert_eq!(PlatformDevice::decode(p.encode()), Some(p));
        // Unknown bus codes are rejected.
        let bad = 2u64 | (3u64 << 8);
        assert_eq!(PlatformDevice::decode(bad), None);
    }

    #[test]
    fn opcodes_stable() {
        assert_eq!((IF_PLATFORM, OP_DEVICE_COUNT, OP_DEVICE_BY_ID, OP_LIST, OP_INFO, OP_IRQ_ISSUE,
                    OP_PCI_READ, OP_PCI_ENUM),
                   (22, 1, 2, 3, 4, 5, 6, 7));
        assert_eq!((OP_ACPI_RSDP, OP_ACPI_FIND, OP_ACPI_READ, OP_POWER_OFF, OP_RESET),
                   (8, 9, 10, 11, 12));
        assert_eq!((OP_DOMAIN_INFO, OP_DOMAIN_CREATE, OP_DOMAIN_MAP, OP_DOMAIN_UNMAP),
                   (13, 14, 15, 16));
        assert_eq!(OP_DOMAIN_DESTROY, 19);
    }
}
