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
}
