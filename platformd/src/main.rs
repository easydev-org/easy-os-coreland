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
use platformd::{Inventory, OP_ACPI_FIND, OP_ACPI_READ, OP_ACPI_RSDP, OP_DEVICE_BY_ID,
               OP_DEVICE_COUNT, OP_DOMAIN_CREATE, OP_DOMAIN_DESTROY, OP_DOMAIN_FAULT, OP_DOMAIN_INFO,
               OP_DOMAIN_MAP, OP_DOMAIN_UNMAP, OP_DEVICE_RID, OP_INFO, OP_IRQ_ISSUE, OP_LIST,
               OP_IOPORT_ISSUE, OP_HOTPLUG, OP_PCI_ENUM, OP_PCI_READ, OP_POWER_OFF, OP_POWER_INFO, OP_RESET};
use acpi::AcpiState;

/// Fixed VA where the platform service maps the PCI ECAM config-space Frame
/// (one 4 KiB page covering the first 256 PCI buses x 32 dev x 8 func would be
/// 1 GiB; the x86 microvm exposes a 256 MiB ECAM window at 0xe000_0000, so the
/// service maps the 2 MiB-aligned window as needed via the device untyped).
#[cfg(target_arch = "riscv64")]
const ECAM_VA: u64 = 0x3E_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ECAM_VA: u64 = 0x7100_0000_0000;

/// One DMA domain (issue #18): a seL4 `IOMMU` DMA-domain brokered over the
/// seL4 IOMMU / IO page-table ABI. The broker holds the minted per-device
/// IOSpace capability (CapData domainID + PCI requester id) and the
/// IOPageTable objects it created for the device's second-level tree; leaves
/// map caller-provided 4 KiB Frames with `X86_Page_Map_IO` (identity IOVA ==
/// frame physical address). The Frame caps are kept alive in `leaves` so the
/// leaf survives until OP_DOMAIN_UNMAP.
const MAX_TABLES: usize = 16;
const MAX_LEAVES: usize = 64;
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Domain {
    rid: u16,
    domain: u16,
    ios_cap: u64,
    root_cap: u64,
    tables: [(u64, u64, u8); MAX_TABLES], // (aligned base, IOPageTable cap, level)
    n_tables: usize,
    leaves: [(u64, u64); MAX_LEAVES],     // (iova, mapped Frame cap)
    n_leaves: usize,
}

struct PlatformSrv {
    inv: Inventory,
    /// Startup cap slots for the device frames (indexed like the inventory).
    frames: [u64; platformd::MAX_DEVICES],
    nframes: usize,
    /// seL4 IRQControl capability (delegated by init; slot 3).
    irq_control: u64,
    /// Bitmap of PCI functions seen by the last OP_HOTPLUG scan (dev*8+func).
    hotplug_seen: u64,
    /// PCI ECAM config-space base VA (0 = no ECAM).
    ecam_va: u64,
    /// Size in bytes of the mapped ECAM window (0 = none).
    ecam_len: u64,
    /// ACPI table / power-management state (issue #19).
    acpi: AcpiState,
    /// Root task's master IOSpace cap (identity cloned by init; 0 = no IOMMU).
    ios_space: u64,
    /// PCI requester ids known to this platform instance (inventory): the
    /// broker only mints IOSpace caps for these (P1.4 least privilege).
    #[allow(dead_code)]
    pci_rids: [u16; 32],
    #[allow(dead_code)]
    pci_rid_n: usize,
    /// DMA domains (issue #18).
    #[allow(dead_code)]
    domains: [Option<Domain>; 8],
}

/// Tear down one DMA domain: unmap/delete every leaf, unmap/delete the
/// IOPageTable tree, then delete the IOSpace cap (seL4 unmapVTDContextEntry
/// clears the device's context entry and invalidates the IOTLB). x86 VT-d
/// only (the aarch64 build has no IOPageTable ABI wrappers).
#[cfg(target_arch = "x86_64")]
unsafe fn teardown_domain(dom: &Domain) {
    for li in 0..dom.n_leaves {
        let cap = dom.leaves[li].1;
        let _ = e::frame_unmap(cap);
        let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64);
    }
    // Only the final capability may unmap an IOPageTable (seL4 RevokeFirst):
    // the cap re-mapped the table into the parent as a derived child, so drop
    // it first (its mapping is removed by the final delete), then unmap the
    // original (detaches the tree slot, clears the table page) and delete it.
    for ti in (0..dom.n_tables).rev() {
        let (base, cap, lvl) = dom.tables[ti];
        let _ = (base, lvl);
        let _ = e::iopt_unmap(cap);
        let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64);
    }
    let _ = e::cnode_delete(dom.root_cap, e::ROOT_DEPTH as u64);
    let _ = e::cnode_delete(dom.ios_cap, e::ROOT_DEPTH as u64);
}


impl Server for PlatformSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = match req.op {
            OP_DEVICE_COUNT => Ok(self.inv.len() as u64),
            OP_INFO => Ok(self.inv.info_word()),
            OP_LIST => {
                let i = req.word(0) as usize;
                Ok(self.inv.at(i).map(platformd::pack_list_word).unwrap_or(u64::MAX))
            }
            OP_DEVICE_BY_ID => {
                // Only a virtio-mmio device owns an MMIO window Frame; PCI
                // functions are configured through OP_DEVICE_RID + ECAM/BAR.
                match self.inv.by_id(req.word(0) as u8) {
                    Some(dev) if dev.bus == platformd::Bus::Mmio => {
                        // Find the frame slot registered for this did (frames
                        // are listed in the same order as the inventory).
                        let mut slot = 0u64;
                        for k in 0..self.inv.len() {
                            if let Some(d) = self.inv.at(k) {
                                if d.did == req.word(0) as u8 && d.bus == platformd::Bus::Mmio && k < self.nframes {
                                    slot = self.frames[k];
                                    break;
                                }
                            }
                        }
                        if slot == 0 { Err(easy_svc::errno::ENOENT) }
                        else { return session::Action::ReplyCaps(session::Reply::ok(0), [slot, 0, 0], 1); }
                    }
                    _ => Err(easy_svc::errno::ENOENT),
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
            OP_IOPORT_ISSUE => unsafe {
                // Forward to init's OP_IOPORT_ISSUE (the root task holds the
                // IOPortControl cap) and pass the issued cap back to the caller.
                if self.irq_control == 0 { Err(easy_svc::errno::ENOSYS) } else {
                    let words = [req.word(0), req.word(1)];
                    e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
                    let info = e::mi_new(easy_svc::initctl::OP_IOPORT_ISSUE as u64, 0, 0, 2);
                    e::call(self.irq_control, info, &words, &[]);
                    let mut rep = [0u64; 2];
                    let _ = e::ipc_get_msg(&mut rep);
                    let r = session::Reply(rep[0]);
                    if r.is_err() { Err(r.errno()) } else {
                        let slot = easy_svc::ipc::RECV_SLOT;
                        if e::debug_cap_identify(slot) != 19 {
                            let _ = e::cnode_delete(slot, e::ROOT_DEPTH as u64);
                            Err(easy_svc::errno::EINVAL)
                        } else {
                            return session::Action::ReplyCaps(session::Reply::ok(0), [slot, 0, 0], 1);
                        }
                    }
                }
            },
            OP_HOTPLUG => {
                if self.ecam_va == 0 { Ok(0) } else {
                    // Scan all buses/devices/functions for present functions
                    // (vendor != 0xffff) and count how many are new since the
                    // last scan (kept in a small bitmap in PlatformSrv).
                    let mut newly = 0u64;
                    let mut seen = 0u64;
                    for bus in 0..=0u8 {
                        for dev in 0..32u8 {
                            for func in 0..8u8 {
                                let addr = platformd::PciAddr { bus, dev, func };
                                let off = platformd::ecam_offset(addr, 0);
                                if off + 4 > self.ecam_len { continue; }
                                let d0 = unsafe { core::ptr::read_volatile((self.ecam_va + off) as *const u32) };
                                if platformd::decode_vendor_device(d0).is_some() {
                                    let bit = (dev as u64) * 8 + func as u64;
                                    if bit < 64 {
                                        let mask = 1u64 << bit;
                                        if self.hotplug_seen & mask == 0 { newly += 1; }
                                        self.hotplug_seen |= mask;
                                        seen += 1;
                                    }
                                }
                            }
                        }
                    }
                    let _ = seen;
                    Ok(newly)
                }
            }
            OP_PCI_READ => {
                let (addr, reg) = platformd::decode_pci_word(req.word(0));
                let width = req.word(1) as u8;
                if self.ecam_va == 0 || !platformd::pci_access_ok(reg, width) {
                    Err(easy_svc::errno::EINVAL)
                } else {
                    let off = platformd::ecam_offset(addr, reg);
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
                    let (addr, _) = platformd::decode_pci_word(req.word(0));
                    let off = platformd::ecam_offset(addr, 0);
                    if off + 4 > self.ecam_len { Err(easy_svc::errno::EINVAL) } else {
                        let d0 = unsafe { core::ptr::read_volatile((self.ecam_va + off) as *const u32) };
                        match platformd::decode_vendor_device(d0) {
                            Some(v) => Ok(v as u64),
                            None => Err(easy_svc::errno::ENOENT),
                        }
                    }
                }
            }
            OP_DOMAIN_INFO => {
                if self.ios_space == 0 { Ok(0) } else { Ok(platformd::domain_info_word()) }
            }
            OP_DOMAIN_CREATE | OP_DOMAIN_MAP | OP_DOMAIN_UNMAP | OP_DOMAIN_FAULT | OP_DEVICE_RID
            | OP_DOMAIN_DESTROY => {
                self.handle_domain(req)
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
            OP_POWER_INFO => {
                let mut w = 0u64;
                if self.acpi.rsdp_pa != 0 { w |= 1; }
                if self.acpi.fadt.is_some() { w |= 2; }
                if let Some(t) = self.acpi.s5_slp_typ { w |= ((t as u64) + 1) << 8; }
                w |= (self.acpi.table_pages & 0xff) << 16;
                Ok(w)
            }
            OP_POWER_OFF => unsafe {
                // On success the machine powers off (QEMU exits) and the reply
                // never arrives; an Err is returned when no sleep register exists.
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



/// PCI device id -> virtio DeviceID (mirrors virtio-core::pci::virtio_device_type):
/// modern 0x1040+d; transitional 0x1000=net, 0x1001=blk, 0x1002=balloon,
/// 0x1003=console, 0x1005=rng.
#[allow(dead_code)]
fn virtio_did_of(pci_device: u16) -> u32 {
    let d = pci_device as u32;
    if d >= 0x1040 && d < 0x1080 { d - 0x1040 }
    else { match d { 0x1000 => 1, 0x1001 => 2, 0x1002 => 5, 0x1003 => 3, 0x1005 => 4, _ => 0 } }
}

impl PlatformSrv {
    /// True when the platform's ECAM window covers function `rid` (bus 0).
    #[allow(dead_code)]
    fn ecam_va_covers(&self, rid: u16) -> bool {
        if self.ecam_va == 0 { return false; }
        let dev = (rid >> 3) as u8;
        let func = (rid & 7) as u8;
        platformd::ecam_offset(platformd::PciAddr { bus: 0, dev, func }, 0) + 4 <= self.ecam_len
    }

    /// DMA-domain broker ops (issue #18). seL4 x86 VT-d only; other
    /// architectures have no IOMMU capability ABI.
    #[cfg(target_arch = "x86_64")]
    fn handle_domain(&mut self, req: Request) -> Result<u64, u32> {
        match req.op {
            OP_DEVICE_RID => {
                // Resolve the PCI requester id (bus<<8|dev<<3|fun) of the virtio
                // device with DeviceID `word0` by scanning the ECAM config
                // space for vendor 0x1af4 (virtio) and matching the PCI
                // device id: transitional = 0x1000 + did, modern = 0x1040 + did.
                // Prefer the RID list init handed over (PLATFORM_PCI_RIDS): the
                // broker may only act for devices in its inventory. Otherwise
                // fall back to the ECAM scan (only when the platform's ECAM
                // window actually covers bus 0 functions).
                let want = req.word(0) as u32;
                if self.pci_rid_n != 0 {
                    let mut found = None;
                    for i in 0..self.pci_rid_n {
                        let rid = self.pci_rids[i];
                        if !self.ecam_va_covers(rid) { continue; }
                        let (dev, func) = ((rid >> 3) as u8, (rid & 7) as u8);
                        let off = platformd::ecam_offset(platformd::PciAddr { bus: 0, dev, func }, 0);
                        if off + 4 > self.ecam_len { continue; }
                        let d0 = unsafe { core::ptr::read_volatile((self.ecam_va + off) as *const u32) };
                        let vendor = (d0 & 0xffff) as u16;
                        let device = (d0 >> 16) as u16;
                        if vendor == platformd::VIRTIO_PCI_VENDOR && virtio_did_of(device) == want {
                            found = Some(rid); break;
                        }
                    }
                    return match found { Some(rid) => Ok(rid as u64), None => Err(easy_svc::errno::ENOENT) };
                }
                if self.ecam_va == 0 { Err(easy_svc::errno::ENOSYS) } else {
                    let mut found = None;
                    'scan: for dev in 0..32u8 {
                        for func in 0..8u8 {
                            let off = platformd::ecam_offset(platformd::PciAddr { bus: 0, dev, func }, 0);
                            if off + 4 > self.ecam_len { break 'scan; }
                            let d0 = unsafe { core::ptr::read_volatile((self.ecam_va + off) as *const u32) };
                            if d0 == 0xffff_ffff { if func == 0 { break; } else { continue; } }
                            let vendor = (d0 & 0xffff) as u16;
                            let device = (d0 >> 16) as u16;
                            if vendor == platformd::VIRTIO_PCI_VENDOR && virtio_did_of(device) == want {
                                found = Some(((0u16) << 8) | ((dev as u16) << 3) | (func as u16));
                                break 'scan;
                            }
                        }
                    }
                    match found { Some(rid) => Ok(rid as u64), None => Err(easy_svc::errno::ENOENT) }
                }
            }
            OP_DOMAIN_CREATE => unsafe {
                let rid = req.word(0) as u16;
                let domain = req.word(1) as u16;
                if self.ios_space == 0 { Err(easy_svc::errno::ENOSYS) }
                else if rid == 0 || domain == 0 || (domain as usize) > platformd::MAX_DOMAINS {
                    Err(easy_svc::errno::EINVAL)
                } else if self.pci_rid_n != 0 && !self.pci_rids[..self.pci_rid_n].contains(&rid) {
                    // P1.4 least privilege: the broker only mints IOSpace
                    // capabilities for PCI functions in its inventory (the
                    // DIDs granted by init), never for arbitrary requester ids.
                    Err(easy_svc::errno::ENOENT)
                } else {
                    // A domain is owned per PCI requester id. The same (rid,
                    // domain) pair is an idempotent re-bind (a driver that
                    // faulted and was restarted re-creates its domain): tear
                    // the old domain down first — unmap/delete every leaf
                    // (Page_Unmap on the mapped Frame copy in seL4 terms),
                    // delete each IOPageTable (IOPageTable_Unmap detaches its
                    // tree slot and clears the table page), then delete the
                    // IOSpace cap (final IOSpace cap deletion clears the
                    // device's context entry via unmapVTDContextEntry). A
                    // restarted driver then re-maps its DMA Frames and the old
                    // domain can never keep stale DMA mappings alive.
                    // A different domain for an already-bound rid (or the same
                    // domain id for another rid) is a conflict: EEXIST — one
                    // PCI function has exactly one DMA domain at a time.
                    if self.domains.iter().any(|d| matches!(d, Some(x) if (x.rid == rid) != (x.domain == domain))) {
                        return Err(easy_svc::errno::EEXIST);
                    }
                    if let Some(di) = self.domains.iter().position(|d| matches!(d, Some(x) if x.rid == rid && x.domain == domain)) {
                        let dom = self.domains[di].take().unwrap();
                        #[cfg(target_arch = "x86_64")]
                        teardown_domain(&dom);
                        #[cfg(not(target_arch = "x86_64"))]
                        let _ = &dom;
                    }
                    let mut ok = false;
                    let mut ios_cap = 0u64;
                    let mut root_cap = 0u64;
                    let cd = platformd::iospace_capdata(domain, rid);
                    let dest = easy_svc::caps::alloc_slot();
                    let mint = e::cnode_mint(dest, e::ROOT_DEPTH as u64, e::SELF_CNODE,
                        self.ios_space, e::ROOT_DEPTH as u64,
                        e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, cd, e::SELF_CNODE);
                    if mint.is_ok() {
                        ios_cap = dest;
                        // Fresh IOPageTable as the device's context root.
                        if let Ok(root) = easy_svc::caps::create(e::OT_X86_IO_PAGE_TABLE, 12) {
                            if e::iopt_map(root, ios_cap, 0).is_ok() { root_cap = root; ok = true; }
                            else { let _ = e::cnode_delete(root, e::ROOT_DEPTH as u64); }
                        }
                        if !ok { let _ = e::cnode_delete(ios_cap, e::ROOT_DEPTH as u64); ios_cap = 0; }
                    }
                    if ok {
                        let slot = self.domains.iter().position(|d| d.is_none()).unwrap_or(0);
                        self.domains[slot] = Some(Domain {
                            rid, domain, ios_cap, root_cap,
                            tables: [(0, 0, 0); MAX_TABLES], n_tables: 0,
                            leaves: [(0, 0); MAX_LEAVES], n_leaves: 0,
                        });
                        Ok(platformd::domain_handle(rid, domain))
                    } else { Err(easy_svc::errno::EIO) }
                }
            }
            OP_DOMAIN_MAP => unsafe {
                let rid = req.word(0) as u16;
                let iova = req.word(1);
                let rights = req.word(2);
                let fcap = req.cap(0);
                let di = match self.domains.iter().position(|d| matches!(d, Some(x) if x.rid == rid)) {
                    Some(i) => i, None => return Err(easy_svc::errno::ENOENT),
                };
                if iova & 0xfff != 0 || fcap == 0 || e::debug_cap_identify(fcap) != 1 {
                    return Err(easy_svc::errno::EINVAL);
                }
                // Ensure the three IOPageTable levels (bits 39/30/21) exist.
                let levels: [u64; 3] = [iova & !((1u64 << 39) - 1), iova & !((1u64 << 30) - 1), iova & !((1u64 << 21) - 1)];
                let mut table_err = false;
                let dom = self.domains[di].as_mut().unwrap();
                for (li, base) in levels.iter().enumerate() {
                    let lvl = (li + 1) as u8;
                    if dom.tables[..dom.n_tables].iter().any(|t| t.0 == *base && t.2 == lvl) { continue; }
                    match easy_svc::caps::create(e::OT_X86_IO_PAGE_TABLE, 12) {
                        Ok(cap) => {
                            if e::iopt_map(cap, dom.ios_cap, *base).is_ok() {
                                if dom.n_tables < MAX_TABLES {
                                    dom.tables[dom.n_tables] = (*base, cap, lvl);
                                    dom.n_tables += 1;
                                } else { let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64); table_err = true; }
                            } else {
                                let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64);
                                table_err = true;
                            }
                        }
                        Err(_) => { table_err = true; }
                    }
                    if table_err { break; }
                }
                if table_err { return Err(easy_svc::errno::EIO); }
                if dom.n_leaves >= MAX_LEAVES { return Err(easy_svc::errno::ENOSPC); }
                // Identity map: IOVA == frame physical address.
                let rw = rights & 0xf;
                match e::frame_map_io(fcap, dom.ios_cap, if rw == 0 { e::CAP_READ_WRITE } else { rw }, iova) {
                    Ok(()) => {
                        // Keep the mapped Frame cap alive past this request
                        // (serve releases RECV_SLOT after the handler): move
                        // it to a fresh persistent slot in our CNode.
                        let keep = easy_svc::caps::alloc_slot();
                        if e::cnode_move(keep, e::ROOT_DEPTH as u64, e::SELF_CNODE, fcap,
                                         e::ROOT_DEPTH as u64, e::SELF_CNODE).is_ok() {
                            dom.leaves[dom.n_leaves] = (iova & !0xfff, keep);
                            dom.n_leaves += 1;
                            Ok(0)
                        } else { Err(easy_svc::errno::EIO) }
                    }
                    Err(er) => {
                        let code = match er {
                            e::Error::FailedLookup => easy_svc::errno::ENOENT,
                            e::Error::DeleteFirst => easy_svc::errno::EEXIST,
                            e::Error::InvalidArgument => easy_svc::errno::EINVAL,
                            _ => easy_svc::errno::EIO,
                        };
                        Err(code)
                    }
                }
            }
            OP_DOMAIN_UNMAP => unsafe {
                let rid = req.word(0) as u16;
                let iova = req.word(1) & !0xfff;
                let mut done = false;
                if let Some(di) = self.domains.iter().position(|d| matches!(d, Some(x) if x.rid == rid)) {
                    let dom = self.domains[di].as_mut().unwrap();
                    if let Some(k) = dom.leaves[..dom.n_leaves].iter().position(|l| l.0 == iova) {
                        let cap = dom.leaves[k].1;
                        let _ = e::frame_unmap(cap);
                        let _ = e::cnode_delete(cap, e::ROOT_DEPTH as u64);
                        dom.leaves[k] = dom.leaves[dom.n_leaves - 1];
                        dom.n_leaves -= 1;
                        done = true;
                    }
                }
                if done { Ok(0) } else { Err(easy_svc::errno::ENOENT) }
            }
            OP_DOMAIN_DESTROY => {
                // Zone exit (P1.2): tear down the DMA domain bound to `rid`.
                let rid = req.word(0) as u16;
                match self.domains.iter().position(|d| matches!(d, Some(x) if x.rid == rid)) {
                    Some(di) => {
                        let dom = self.domains[di].take().unwrap();
                        #[cfg(target_arch = "x86_64")]
                        unsafe { teardown_domain(&dom); }
                        #[cfg(not(target_arch = "x86_64"))]
                        let _ = &dom;
                        Ok(0)
                    }
                    None => Err(easy_svc::errno::ENOENT),
                }
            }
            OP_DOMAIN_FAULT => {
                let mut n = 0u64;
                for i in 0..platformd::MAX_DOMAINS {
                    if i < self.domains.len() && self.domains[i].is_some() { n += 1; }
                }
                // seL4 reports IOMMU faults from the kernel (vtd_handle_fault);
                // expose the number of active domains as a diagnostic only.
                Ok(n)
            }
            _ => Err(easy_svc::errno::ENOSYS),
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    fn handle_domain(&mut self, _req: Request) -> Result<u64, u32> {
        let _ = self;
        Err(easy_svc::errno::ENOSYS)
    }
}


fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        // cap[2] = IF_INIT_CTL endpoint (root-task IRQ issue); device MMIO
        // Frames follow at cap[3..].
        let irq_control = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || rep == 0 { e::console_write(b"[platformd] missing caps\n"); e::exit(1); }
        // Startup cap base: the declared caps (own_ep, own_reply,
        // IF_INIT_CTL, optional io_space) are granted first, then init appends
        // the device frames, ECAM and ACPI Frames right after them. The
        // declared cap count varies (io_space exists only with a DMAR IOMMU),
        // so init passes the first appended startup cap index as env
        // `PLATFORM_CAP_BASE=<n>` (default: 3 declared caps).
        let mut cap_base = 3u64;
        for i in 0..32 {
            let mut buf = [0u8; 64];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"PLATFORM_CAP_BASE=") {
                let v = acpi::parse_hex(rest);
                if v != 0 { cap_base = v; }
            }
        }
        let mut inv = Inventory::new();
        let mut frames = [0u64; platformd::MAX_DEVICES];
        let mut nframes = 0usize;
        for i in 0..32 {
            let mut buf = [0u8; 128];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"PLATFORM_DEVS=") {
                let mut k = 0usize;
                let mut did: u32 = 0; let mut off: u32 = 0; let mut part = 0; let mut pci_entry = false;
                while k <= rest.len() {
                    let c = if k < rest.len() { rest[k] } else { b',' };
                    if c == b':' { part = 1; }
                    else if c == b',' {
                        if did != 0 {
                            // P6.24 unified device model: `did:off` is a
                            // virtio-mmio window (bus 0, gets the next device
                            // Frame cap); `did:p<rid>` is a virtio-pci
                            // function (bus 1, no mmio Frame) sharing the same
                            // Inventory.
                            if pci_entry {
                                let _ = inv.add_pci(did as u8, off as u16);
                            } else {
                                let cap = startup::cap_slot((cap_base + nframes as u64) as usize).unwrap_or(0);
                                if cap != 0 && inv.add_mmio(did as u8, off) {
                                    frames[nframes] = cap; nframes += 1;
                                }
                            }
                        }
                        did = 0; off = 0; part = 0; pci_entry = false;
                    } else if c == b'p' { pci_entry = true; }
                    else if c.is_ascii_digit() {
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
        let mut next_cap = cap_base + nframes as u64;
        if have_ecam {
            let cap = startup::cap_slot(next_cap as usize).unwrap_or(0);
            next_cap += 1;
            if cap != 0 && e::debug_cap_identify(cap) == 1 {
                if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, ECAM_VA, e::CAP_READ_WRITE, 0).is_ok() {
                    ecam_va = ECAM_VA;
                    ecam_len = 4096;
                } else { e::console_write(b"[platformd] ecam map failed\n"); }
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
            let _ = next_cap;
            if cap != 0 && e::debug_cap_identify(cap) == 1 {
                if easy_svc::caps::frame_map(cap, e::SELF_VSPACE, acpi::GED_VA, e::CAP_READ_WRITE, 0).is_ok() {
                    acpi.ged_base = acpi_ged_base;
                }
            }
        }
        if acpi.table_base != 0 { acpi.parse_fadt(); }
        // issue #18: the master IOSpace capability (seL4 io_space_cap, tag 15)
        // is granted by init only when a DMAR IOMMU exists; locate it by type
        // in the startup cap list (it may be absent).
        let mut ios_space = 0u64;
        if let Some((_, _, ncaps)) = startup::header() {
            for i in 0..ncaps.min(startup::MAX_CAPS) {
                if let Some(c) = startup::cap_slot(i) {
                    if c != 0 && e::debug_cap_identify(c) == 15 { ios_space = c; break; }
                }
            }
        }
        // The appended startup caps (device frames, ECAM, ACPI, GED) are
        // placed by init at slots 64.. (seL4 initial-cap region). Keep the
        // dynamic slot allocator above them so freshly retyped/minted
        // objects (IOSpace caps, IOPageTables, Frame copies) never overwrite
        // an init-granted capability.
        {
            let mut hi = 0u64;
            if let Some((_, _, ncaps)) = startup::header() {
                for i in 0..ncaps.min(startup::MAX_CAPS) {
                    if let Some(c) = startup::cap_slot(i) { if c > hi { hi = c; } }
                }
            }
            if hi != 0 { easy_svc::caps::bump_slot_allocator(hi + 1); }
        }
        let mut domains: [Option<Domain>; 8] = [None; 8];
        let _ = &mut domains;
        // Satisfy the inventory-order frame lookup.
        let mut pci_rids = [0u16; 32];
        let mut pci_rid_n = 0usize;
        for i in 0..32 {
            let mut buf = [0u8; 160];
            let n = startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"PLATFORM_PCI_RIDS=") {
                let mut v: u32 = 0; let mut have = false;
                for &c in rest {
                    if c.is_ascii_digit() { v = v * 10 + (c - b'0') as u32; have = true; }
                    else if c == b',' || c == 0 {
                        if have && pci_rid_n < pci_rids.len() { pci_rids[pci_rid_n] = v as u16; pci_rid_n += 1; }
                        v = 0; have = false;
                    }
                }
                if have && pci_rid_n < pci_rids.len() { pci_rids[pci_rid_n] = v as u16; pci_rid_n += 1; }
                break;
            }
        }
        session::serve(ep, rep, PlatformSrv { inv, frames, nframes, irq_control, hotplug_seen: 0, ecam_va, ecam_len, acpi, ios_space, domains, pci_rids, pci_rid_n })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[platformd] panic\n");
    e::exit(127)
}
