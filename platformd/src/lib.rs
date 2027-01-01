//! platform — device inventory and platform mechanism service.
//!
//! The device scan itself (listing virtio-mmio windows from BootInfo's device
//! untypeds) stays a pure mechanism in the driver layer; this crate holds the
//! host-testable inventory/protocol logic so init no longer needs to know
//! device IDs: drivers ask `platform` for a device by virtio DeviceID and get
//! a Frame cap back.
//!
//! Wire protocol (`IF_PLATFORM = 22`):
//!   OP_DEVICE_COUNT (1) -> number of virtio devices discovered
//!   OP_DEVICE_BY_ID (2): word0 = virtio DeviceID -> Frame cap (MMIO window)
//!   OP_LIST         (3): word0 = index -> (did | window_off<<16)
//!   OP_INFO         (4) -> (devices & 0xffff) | (version << 16)

#![no_std]
#![allow(unsafe_code)]

pub const IF_PLATFORM: u16 = 22;
pub const OP_DEVICE_COUNT: u32 = 1;
pub const OP_DEVICE_BY_ID: u32 = 2;
pub const OP_LIST: u32 = 3;
pub const OP_INFO: u32 = 4;
/// Issue an seL4 IRQ handler for a device interrupt (IRQ/MSI routing outside
/// init). word0 = irq, word1 = flags (x86: ioapic<<16 | pin<<8 | level<<1 |
/// polarity; aarch64/riscv: bit0 = trigger), word2.. = arch payload.
/// The issued IRQHandler cap is returned to the caller in its receive slot.
pub const OP_IRQ_ISSUE: u32 = 5;
/// PCI/ECAM configuration space access (issue #17): word0 = bus<<24 | dev<<16
/// | func<<8 | offset (low 8 bits are the config-space register offset; the
/// ECAM access must stay within the 4 KiB config page of the function).
/// word1 = width (1, 2 or 4 bytes). Returns the register value, or EINVAL when
/// out of range. `OP_PCI_ENUM` (7) returns the vendor/device of the function
/// at (bus, dev, func) packed as vendor | device<<16, or ENOENT when the
/// function is absent (vendor 0xffff).
pub const OP_PCI_READ: u32 = 6;
pub const OP_PCI_ENUM: u32 = 7;
/// ACPI discovery + power management (issue #19).
///   OP_ACPI_RSDP (8) -> RSDP physical address (0 = no ACPI)
///   OP_ACPI_FIND (9): word0 = 4-byte signature -> table physical address
///   OP_ACPI_READ (10): word0 = pa, word1 = offset, word2 = width -> value
///   OP_POWER_OFF (11) -> ACPI S5 power off (does not return on success)
///   OP_RESET (12)     -> ACPI reset (does not return on success)
pub const OP_ACPI_RSDP: u32 = 8;
pub const OP_ACPI_FIND: u32 = 9;
pub const OP_ACPI_READ: u32 = 10;
pub const OP_POWER_OFF: u32 = 11;
pub const OP_RESET: u32 = 12;
/// DMA-domain brokering (issue #18): seL4 IOSpace / IOPageTable / X86_Page_Map_IO
/// ABI only, no easyos-private kernel extension.
///   OP_DOMAIN_INFO (13) -> 0 when no IOMMU (ACPI DMAR absent): drivers fall
///     back to direct physical DMA. Else `(MAX_DOMAINS & 0xffff) | (PROTOCOL_VERSION << 16)`.
///   OP_DOMAIN_CREATE (14): word0 = pci_request_id (bus<<8|dev<<3|func),
///     word1 = domain id (1..=MAX_DOMAINS). Mints an seL4
///     `seL4_X86_IOSpace_CapData` IOSpace cap (domainID, pciBus/pciDev/pciFun)
///     and maps a fresh IOPageTable as the device's context root. Returns the
///     domain handle `(rid << 16) | domain`.
///   OP_DOMAIN_MAP (15): word0 = rid, word1 = iova (page aligned), word2 =
///     rights (CAP_READ|CAP_WRITE), extra cap = 4 KiB Frame. Builds the
///     second-level IOPageTables as needed (OT_X86_IO_PAGE_TABLE retyped from
///     the broker's untyped) and installs the leaf with `X86_Page_Map_IO`
///     (identity: IOVA == frame physical address).
///   OP_DOMAIN_UNMAP (16): word0 = rid, word1 = iova -> removes the leaf
///     (`Page_Unmap` on the broker's mapped copy).
///   OP_DOMAIN_FAULT (17) -> number of active domains (diagnostic; seL4
///     reports IOMMU faults from the kernel, `vtd_handle_fault`).
pub const OP_DOMAIN_INFO: u32 = 13;
pub const OP_DOMAIN_CREATE: u32 = 14;
pub const OP_DOMAIN_MAP: u32 = 15;
pub const OP_DOMAIN_UNMAP: u32 = 16;
pub const OP_DOMAIN_FAULT: u32 = 17;
/// Resolve the PCI requester id (bus<<8 | dev<<3 | fun) of the virtio device
/// with virtio DeviceID `word0` (needed for OP_DOMAIN_CREATE on q35/PCI).
/// Returns the rid, or ENOENT when not found (no PCI ECAM / not a PCI device).
pub const OP_DEVICE_RID: u32 = 18;
/// Tear down the DMA domain of `rid` (unmap all leaves, unmap/delete the
/// IOPageTable tree, delete the IOSpace cap -> the kernel clears the device's
/// context entry and issues the IOTLB invalidation). Used by `zoned` when a
/// zone exits (P1.2: IOMMU domain x zone).
pub const OP_DOMAIN_DESTROY: u32 = 19;
/// Issue an x86 IOPort capability for [first_port, last_port] (moe-style I/O
/// port broker): forwards to `init` OP_IOPORT_ISSUE and returns the cap in
/// the caller's receive slot.
pub const OP_IOPORT_ISSUE: u32 = 20;
/// PCI hotplug scan: re-enumerates the ECAM bus and returns the number of
/// newly appeared functions (since the last scan). 0 when ECAM is absent.
pub const OP_HOTPLUG: u32 = 21;
/// ACPI power-management status: packed word
///   bit0 rsdp present | bit1 FADT parsed | bits 8..15 (s5_slp_typ + 1, 0=none)
///   | bits 16..23 table pages.
pub const OP_POWER_INFO: u32 = 22;

/// virtio PCI vendor id (transitional 0x1000 + device id, modern 0x1040 + did).
pub const VIRTIO_PCI_VENDOR: u16 = 0x1af4;
pub const PROTOCOL_VERSION: u64 = 1;
pub const MAX_DEVICES: usize = 32;
/// Maximum simultaneous DMA domains (seL4 `MAX_IOMMU_DOMAINS`-scale).
pub const MAX_DOMAINS: usize = 8;
/// Maximum mapped 4 KiB DMA pages kept by the broker (per domain totals).
pub const MAX_DOMAIN_FRAMES: usize = 1024;

/// seL4 `seL4_X86_IOSpace_CapData` word:
/// `[63:61] pciFun | [60:56] pciDev | [55:48] pciBus | [47:32] domainID`.
pub const fn iospace_capdata(domain_id: u16, rid: u16) -> u64 {
    let bus = ((rid >> 8) & 0xff) as u64;
    let dev = ((rid >> 3) & 0x1f) as u64;
    let fun = (rid & 0x7) as u64;
    ((domain_id as u64) << 32) | (bus << 48) | (dev << 56) | (fun << 61)
}

/// `(rid << 16) | domain` domain handle returned by OP_DOMAIN_CREATE.
pub const fn domain_handle(rid: u16, domain: u16) -> u64 {
    ((rid as u64) << 16) | (domain as u64)
}

/// Info word for OP_DOMAIN_INFO when an IOMMU is present.
pub const fn domain_info_word() -> u64 {
    (MAX_DOMAINS as u64 & 0xffff) | (PROTOCOL_VERSION << 16)
}

/// Bus attachment of a discovered virtio device (P6.24 unified device model).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bus {
    /// virtio-mmio window in the seL4 device untyped (window_off = offset).
    Mmio = 0,
    /// virtio-pci function (addr = PCI requester id bus<<8|dev<<3|func).
    Pci = 1,
}
impl Bus {
    pub const fn code(self) -> u8 { self as u8 }
}

/// One discovered virtio device on any bus (host-testable).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Device {
    pub did: u8,
    pub bus: Bus,
    /// Bus-local address: virtio-mmio window offset or PCI requester id.
    pub addr: u32,
}

#[derive(Clone, Copy)]
pub struct Inventory {
    items: [Option<Device>; MAX_DEVICES],
    n: usize,
}

impl Inventory {
    pub const fn new() -> Inventory {
        Inventory { items: [None; MAX_DEVICES], n: 0 }
    }
    pub fn len(&self) -> usize { self.n }
    pub fn is_empty(&self) -> bool { self.n == 0 }
    /// Register a device on a bus. `did` is unique per bus (one mmio window
    /// and one PCI function of a given virtio type are kept; duplicates on the
    /// same bus are rejected, the same did on different buses is allowed).
    pub fn add(&mut self, did: u8, bus: Bus, addr: u32) -> bool {
        if self.n >= MAX_DEVICES
            || self.items[..self.n].iter().flatten().any(|x| x.did == did && x.bus == bus)
        {
            return false;
        }
        self.items[self.n] = Some(Device { did, bus, addr });
        self.n += 1;
        true
    }
    /// Convenience: mmio device at window offset `window_off` (bus 0).
    pub fn add_mmio(&mut self, did: u8, window_off: u32) -> bool {
        self.add(did, Bus::Mmio, window_off)
    }
    /// Convenience: PCI function with requester id `rid`.
    pub fn add_pci(&mut self, did: u8, rid: u16) -> bool {
        self.add(did, Bus::Pci, rid as u32)
    }
    /// First device with virtio DeviceID `did` (prefers the mmio bus, matching
    /// the pre-unified lookup order; PCI is the fallback transport).
    pub fn by_id(&self, did: u8) -> Option<Device> {
        self.items[..self.n].iter().flatten()
            .find(|d| d.did == did && d.bus == Bus::Mmio)
            .or_else(|| self.items[..self.n].iter().flatten().find(|d| d.did == did))
            .copied()
    }
    /// Device at inventory index `i`.
    pub fn at(&self, i: usize) -> Option<Device> {
        if i < self.n { self.items[i] } else { None }
    }
    /// Device on a specific bus with virtio `did`.
    pub fn find(&self, did: u8, bus: Bus) -> Option<Device> {
        self.items[..self.n].iter().flatten().find(|d| d.did == did && d.bus == bus).copied()
    }
    pub fn info_word(&self) -> u64 {
        (self.n as u64 & 0xffff) | (PROTOCOL_VERSION << 16)
    }
}

/// OP_LIST wire encoding: did | bus<<8 | addr<<16 (u64::MAX = no entry).
pub const fn pack_list_word(d: Device) -> u64 {
    d.did as u64 | ((d.bus.code() as u64) << 8) | ((d.addr as u64) << 16)
}

/// Encode an `OP_IRQ_ISSUE` request for x86 IOAPIC:
/// word0 = irq (0-relative to irq_user_min=8), word1 = flags
/// (ioapic<<16 | pin<<8 | level<<1 | polarity), word2 = destination IRQHandler
/// slot index in the caller's root CNode.
pub const fn irq_issue_words(irq: u16, ioapic: u8, pin: u8, level: u8, polarity: u8,
                            dest_slot: u16) -> [u64; 3] {
    let flags = (ioapic as u64) << 16 | (pin as u64) << 8 | (level as u64) << 1 | (polarity as u64 & 1);
    [irq as u64, flags, dest_slot as u64]
}

/// Encode an `OP_IRQ_ISSUE` request for aarch64/riscv trigger IRQs:
/// word0 = irq, word1 = trigger flag (bit0), word2 = destination slot.
pub const fn irq_trigger_words(irq: u16, trigger: bool, dest_slot: u16) -> [u64; 3] {
    [irq as u64, if trigger { 1 } else { 0 }, dest_slot as u64]
}

/// One PCI function address (bus/dev/func) and its config-space location.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PciAddr {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
}

/// ECAM config-space offset of `addr`'s register `reg` inside a 4 KiB config
/// page: ((bus << 8 | dev << 3 | func) << 12) + reg.
pub const fn ecam_offset(addr: PciAddr, reg: u16) -> u64 {
    let devfn = ((addr.dev as u64 & 0x1f) << 3) | (addr.func as u64 & 0x7);
    (((addr.bus as u64) << 8) | devfn) << 12 | (reg as u64 & 0xfff)
}

/// True when the register access `[reg, reg+width)` stays inside one aligned
/// PCI config dword window (seL4/libpci convention: 1/2/4-byte accesses at
/// naturally aligned offsets inside 0x000..0x1000).
pub const fn pci_access_ok(reg: u16, width: u8) -> bool {
    if width != 1 && width != 2 && width != 4 { return false; }
    if reg as u32 + width as u32 > 0x1000 { return false; }
    (reg as u32) & (width as u32 - 1) == 0
}

/// Decode the `OP_PCI_READ` address word: bus[31:24], dev[23:16], func[15:8],
/// reg[7:0].
pub const fn decode_pci_word(w: u64) -> (PciAddr, u16) {
    let addr = PciAddr { bus: (w >> 24) as u8, dev: (w >> 16) as u8, func: (w >> 8) as u8 };
    (addr, (w & 0xff) as u16)
}

/// Pack vendor/device of a config-space dword 0: `vendor | device << 16`
/// (returns None for an absent function: vendor 0xffff).
pub const fn decode_vendor_device(dword0: u32) -> Option<u32> {
    let vendor = dword0 & 0xffff;
    if vendor == 0xffff { None } else { Some(dword0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inventory_adds_finds_and_lists() {
        let mut inv = Inventory::new();
        assert!(inv.is_empty());
        assert!(inv.add_mmio(2, 0));
        assert!(inv.add_mmio(16, 0x200));
        assert!(inv.add_mmio(4, 0x400));
        assert!(!inv.add_mmio(2, 0x600)); // duplicate id on same bus rejected
        assert_eq!(inv.len(), 3);
        assert_eq!(inv.by_id(16), Some(Device { did: 16, bus: Bus::Mmio, addr: 0x200 }));
        assert_eq!(inv.by_id(99), None);
        assert_eq!(inv.at(1), Some(Device { did: 16, bus: Bus::Mmio, addr: 0x200 }));
        assert_eq!(inv.at(9), None);
        assert_eq!(inv.info_word() & 0xffff, 3);
        assert_eq!(inv.info_word() >> 16, PROTOCOL_VERSION);
    }

    #[test]
    fn inventory_unifies_mmio_and_pci_buses() {
        // P6.24: one inventory models both transports. The same virtio did may
        // exist on mmio and PCI; the mmio device is preferred by by_id, and a
        // specific bus lookup selects either.
        let mut inv = Inventory::new();
        assert!(inv.add_mmio(16, 0x100));
        assert!(inv.add_pci(16, 0x018)); // bus 0 dev 3 func 0
        assert!(inv.add_pci(2, 0x020));
        assert!(!inv.add_pci(2, 0x028)); // duplicate did on the PCI bus
        assert_eq!(inv.len(), 3);
        assert_eq!(inv.by_id(16).unwrap().bus, Bus::Mmio);
        assert_eq!(inv.find(16, Bus::Pci).unwrap().addr, 0x018);
        assert_eq!(inv.find(2, Bus::Pci).unwrap().addr, 0x020);
        assert_eq!(inv.find(2, Bus::Mmio), None);
        // No mmio device of did 2 -> by_id returns the PCI function.
        assert_eq!(inv.by_id(2).unwrap().bus, Bus::Pci);
        // OP_LIST packing round-trips did, bus and addr.
        let w = pack_list_word(inv.find(2, Bus::Pci).unwrap());
        assert_eq!(w & 0xff, 2);
        assert_eq!((w >> 8) & 0xff, Bus::Pci.code() as u64);
        assert_eq!(w >> 16, 0x020);
        let wm = pack_list_word(Device { did: 16, bus: Bus::Mmio, addr: 0x100 });
        assert_eq!(wm, 16 | (0x100 << 16));
    }

    #[test]
    fn pci_ecam_addressing() {
        let a = PciAddr { bus: 0, dev: 2, func: 0 };
        assert_eq!(ecam_offset(a, 0), 0x10000);
        assert_eq!(ecam_offset(PciAddr { bus: 1, dev: 0, func: 1 }, 0x18), 0x101018);
        let (addr, reg) = decode_pci_word((0x0100_0000u64 << 0) | (2 << 16) | (0 << 8) | 0x10);
        assert_eq!(addr, PciAddr { bus: 1, dev: 2, func: 0 });
        assert_eq!(reg, 0x10);
        assert!(pci_access_ok(0x10, 4));
        assert!(pci_access_ok(0x12, 2));
        assert!(pci_access_ok(0x13, 1));
        assert!(!pci_access_ok(0x12, 4));
        assert!(!pci_access_ok(0x1000, 1));
        assert!(!pci_access_ok(0, 3));
        assert_eq!(decode_vendor_device(0x1af4_1000), Some(0x1af4_1000));
        assert_eq!(decode_vendor_device(0xffff_ffff), None);
    }

    #[test]
    fn iospace_capdata_layout() {
        // seL4_X86_IOSpace_CapData: domainID 16 @32, pciBus 8 @48, dev 5 @56,
        // fun 3 @61; rid = bus<<8 | dev<<3 | fun.
        let w = iospace_capdata(5, 0x18); // bus 0, dev 3, fun 0
        assert_eq!((w >> 32) & 0xffff, 5);
        assert_eq!((w >> 48) & 0xff, 0);
        assert_eq!((w >> 56) & 0x1f, 3);
        assert_eq!((w >> 61) & 0x7, 0);
        let w2 = iospace_capdata(1, (2 << 8) | (7 << 3) | 3);
        assert_eq!((w2 >> 48) & 0xff, 2);
        assert_eq!((w2 >> 56) & 0x1f, 7);
        assert_eq!((w2 >> 61) & 0x7, 3);
        assert_eq!(domain_handle(0x18, 5), (0x18 << 16) | 5);
        assert_eq!(domain_info_word() & 0xffff, MAX_DOMAINS as u64);
        assert_eq!(domain_info_word() >> 16, PROTOCOL_VERSION);
    }

    #[test]
    fn irq_issue_wire_packing() {
        let w = irq_issue_words(5, 0, 11, 1, 0, 96);
        assert_eq!(w[0], 5);
        assert_eq!(w[1], (11 << 8) | (1 << 1));
        assert_eq!(w[2], 96);
        let t = irq_trigger_words(50, true, 97);
        assert_eq!(t, [50, 1, 97]);
    }
}
