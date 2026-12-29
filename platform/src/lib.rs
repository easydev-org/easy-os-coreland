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
pub const PROTOCOL_VERSION: u64 = 1;
pub const MAX_DEVICES: usize = 32;

/// One discovered virtio-mmio device (host-testable).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Device {
    pub did: u8,
    pub window_off: u32,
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
    pub fn add(&mut self, did: u8, window_off: u32) -> bool {
        if self.n >= MAX_DEVICES || self.items.iter().any(|d| matches!(d, Some(x) if x.did == did)) {
            return false;
        }
        self.items[self.n] = Some(Device { did, window_off });
        self.n += 1;
        true
    }
    pub fn by_id(&self, did: u8) -> Option<Device> {
        self.items[..self.n].iter().flatten().find(|d| d.did == did).copied()
    }
    pub fn at(&self, i: usize) -> Option<Device> {
        if i < self.n { self.items[i] } else { None }
    }
    pub fn info_word(&self) -> u64 {
        (self.n as u64 & 0xffff) | (PROTOCOL_VERSION << 16)
    }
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
        assert!(inv.add(2, 0));
        assert!(inv.add(16, 0x200));
        assert!(inv.add(4, 0x400));
        assert!(!inv.add(2, 0x600)); // duplicate id rejected
        assert_eq!(inv.len(), 3);
        assert_eq!(inv.by_id(16), Some(Device { did: 16, window_off: 0x200 }));
        assert_eq!(inv.by_id(99), None);
        assert_eq!(inv.at(1), Some(Device { did: 16, window_off: 0x200 }));
        assert_eq!(inv.at(9), None);
        assert_eq!(inv.info_word() & 0xffff, 3);
        assert_eq!(inv.info_word() >> 16, PROTOCOL_VERSION);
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
    fn irq_issue_wire_packing() {
        let w = irq_issue_words(5, 0, 11, 1, 0, 96);
        assert_eq!(w[0], 5);
        assert_eq!(w[1], (11 << 8) | (1 << 1));
        assert_eq!(w[2], 96);
        let t = irq_trigger_words(50, true, 97);
        assert_eq!(t, [50, 1, 97]);
    }
}
