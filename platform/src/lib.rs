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
    fn irq_issue_wire_packing() {
        let w = irq_issue_words(5, 0, 11, 1, 0, 96);
        assert_eq!(w[0], 5);
        assert_eq!(w[1], (11 << 8) | (1 << 1));
        assert_eq!(w[2], 96);
        let t = irq_trigger_words(50, true, 97);
        assert_eq!(t, [50, 1, 97]);
    }
}
