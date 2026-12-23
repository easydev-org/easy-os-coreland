//! netstack_rs — userspace TCP/IP stack service over virtio-net.
//!
//! The kernel has ZERO net code: it grants this task a virtio-net Device cap
//! (MMIO window) plus shared DMA pages for the RX/TX virtqueues and a frame
//! buffer. This service drives the device itself and runs smoltcp on top:
//!
//!   * ICMP echo ("ping")   — answered automatically by smoltcp's IPv4 layer.
//!   * UDP echo on port 7   — any datagram is echoed back to its sender.
//!   * TCP echo on port 7   — a listening socket; bytes echoed in order, the
//!                            remote half-close (FIN) is honoured.
//!
//! Cap layout (by kind+order, set by init's NET role):
//!   Device#0; SharedPage#0=rxq, #1=txq, #2=rxbuf, #3=data.
//!
//! Config: static IPv4 10.0.2.15/24, gateway 10.0.2.2.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;

use smoltcp::iface::{Config, Interface, Route, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};

use smoltcp::socket::tcp::{Socket as TcpSocket, SocketBuffer as TcpBuffer, State as TcpState};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Cidr};
use core::sync::atomic::{fence, Ordering};

const R_MAGIC: usize = 0x000;
const R_VERSION: usize = 0x004;
const R_STATUS: usize = 0x070;
const R_QNOTIFY: usize = 0x050;
const R_IACK: usize = 0x064;
const R_QSEL: usize = 0x030;
const R_QNUMMAX: usize = 0x034;
const R_QNUM: usize = 0x038;
const R_QREADY: usize = 0x044;
const R_DEVFEA: usize = 0x010;
const R_DRVFEA: usize = 0x020;
const R_FEATSEL_DEV: usize = 0x014;
const R_FEATSEL_DRV: usize = 0x024;
const R_QDESC_LO: usize = 0x080;
const R_QDESC_HI: usize = 0x084;
const R_QDRV_LO: usize = 0x090;
const R_QDRV_HI: usize = 0x094;
const R_QDEV_LO: usize = 0x0a0;
const R_QDEV_HI: usize = 0x0a4;
const R_MAC: usize = 0x100;

const S_ACK: u32 = 1;
const S_DRIVER: u32 = 2;
const S_OK: u32 = 4;
const S_FEATURES_OK: u32 = 8;
const DESC_F_WRITE: u16 = 2;

const QN: usize = 2;
const RXBUFSZ: usize = 2048;
const DESC_OFF: usize = 0;
const AVAIL_OFF: usize = 256;
const USED_OFF: usize = 1024;
const HDR: usize = 12;

const UP: u64 = 0xF001;
const READY: u64 = 0xF002;
const BAD: u64 = 0xFBA0;
const NET_IP: u64 = 0xF010;

#[inline]
// SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
fn rd(base: usize, off: usize) -> u32 { unsafe { core::ptr::read_volatile((base + off) as *const u32) } }
#[inline]
// SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
fn wr(base: usize, off: usize, v: u32) { unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) } }

struct Queue { base: usize, phys: u64, last_used: u16 }

struct VirtioNet {
    mmio: usize,
    rxq: Queue,
    txq: Queue,
    rxb_va: usize,
    mac: [u8; 6],
    tx_avail: u16,
}

impl VirtioNet {
    fn init(mmio: usize, rxq: Queue, txq: Queue, rxb_va: usize, rxb_pa: u64) -> Option<Self> {
        if rd(mmio, R_MAGIC) != 0x7472_6976 { return None; }
        if rd(mmio, R_VERSION) < 2 { return None; }
        wr(mmio, R_STATUS, 0);
        wr(mmio, R_STATUS, S_ACK);
        wr(mmio, R_STATUS, S_ACK | S_DRIVER);
        wr(mmio, R_FEATSEL_DEV, 0); let _ = rd(mmio, R_DEVFEA);
        wr(mmio, R_FEATSEL_DEV, 1); let _ = rd(mmio, R_DEVFEA);
        wr(mmio, R_FEATSEL_DRV, 0); wr(mmio, R_DRVFEA, 0);
        wr(mmio, R_FEATSEL_DRV, 1); wr(mmio, R_DRVFEA, 1);
        wr(mmio, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        if rd(mmio, R_STATUS) & S_FEATURES_OK == 0 { return None; }
        Self::setup_queue(mmio, 0, &rxq)?;
        Self::setup_queue(mmio, 1, &txq)?;
        let desc = (rxq.base + DESC_OFF) as *mut Desc;
        for i in 0..QN {
            // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
            unsafe {
                desc.add(i).write(Desc { addr: rxb_pa + (i * RXBUFSZ) as u64, len: RXBUFSZ as u32, flags: DESC_F_WRITE, next: 0 });
            }
        }
        let avail = (rxq.base + AVAIL_OFF) as *mut u16;
        // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
        unsafe {
            for i in 0..QN { avail.add(2 + i).write_volatile(i as u16); }
            fence(Ordering::SeqCst);
            avail.add(1).write_volatile(QN as u16);
        }
        wr(mmio, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_OK);
        wr(mmio, R_QNOTIFY, 0);
        let mut mac = [0u8; 6];
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        for i in 0..6 { mac[i] = unsafe { core::ptr::read_volatile((mmio + R_MAC + i) as *const u8) }; }
        Some(VirtioNet {
            mmio, rxq: Queue { last_used: 0, ..rxq }, txq: Queue { last_used: 0, ..txq }, rxb_va, mac, tx_avail: 0,
        })
    }

    fn setup_queue(mmio: usize, qsel: u32, q: &Queue) -> Option<()> {
        wr(mmio, R_QSEL, qsel);
        let qmax = rd(mmio, R_QNUMMAX);
        if qmax < QN as u32 { return None; }
        wr(mmio, R_QNUM, QN as u32);
        let dp = q.phys; let ap = q.phys + AVAIL_OFF as u64; let up = q.phys + USED_OFF as u64;
        wr(mmio, R_QDESC_LO, dp as u32); wr(mmio, R_QDESC_HI, (dp >> 32) as u32);
        wr(mmio, R_QDRV_LO, ap as u32);  wr(mmio, R_QDRV_HI, (ap >> 32) as u32);
        wr(mmio, R_QDEV_LO, up as u32);  wr(mmio, R_QDEV_HI, (up >> 32) as u32);
        wr(mmio, R_QREADY, 1);
        Some(())
    }

    fn pop_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        let used = (self.rxq.base + USED_OFF) as *const u16;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        let used_idx = unsafe { used.add(1).read_volatile() };
        if used_idx == self.rxq.last_used { return None; }
        let slot = (self.rxq.last_used % QN as u16) as usize;
        let ring = (self.rxq.base + USED_OFF + 4) as *const u32;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        let id = unsafe { ring.add(2 * slot).read_volatile() } as usize;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        let total = unsafe { ring.add(2 * slot + 1).read_volatile() } as usize;
        self.rxq.last_used = self.rxq.last_used.wrapping_add(1);
        let flen = total.saturating_sub(HDR);
        let n = core::cmp::min(flen, out.len());
        let src = (self.rxb_va + id * RXBUFSZ + HDR) as *const u8;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        for i in 0..n { out[i] = unsafe { core::ptr::read_volatile(src.add(i)) }; }
        let avail = (self.rxq.base + AVAIL_OFF) as *mut u16;
        // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
        unsafe {
            let aidx = avail.add(1).read_volatile();
            avail.add(2 + (aidx % QN as u16) as usize).write_volatile(id as u16);
            fence(Ordering::SeqCst);
            avail.add(1).write_volatile(aidx.wrapping_add(1));
        }
        wr(self.mmio, R_QNOTIFY, 0);
        Some(n)
    }

    fn push_frame(&mut self, frame: &[u8]) -> bool {
        let desc = (self.txq.base + DESC_OFF) as *mut Desc;
        let hdr_va = self.txq.base + USED_OFF + 64;
        let hdr_pa = self.txq.phys + (USED_OFF + 64) as u64;
        // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
        unsafe {
            for i in 0..HDR { core::ptr::write_volatile((hdr_va + i) as *mut u8, 0); }
            let dst = (hdr_va + HDR) as *mut u8;
            for (i, &b) in frame.iter().enumerate() { core::ptr::write_volatile(dst.add(i), b); }
            desc.write(Desc { addr: hdr_pa, len: HDR as u32, flags: 1, next: 1 });
            desc.add(1).write(Desc { addr: hdr_pa + HDR as u64, len: frame.len() as u32, flags: 0, next: 0 });
            let avail = (self.txq.base + AVAIL_OFF) as *mut u16;
            let idx = self.tx_avail;
            avail.add(2 + (idx % QN as u16) as usize).write_volatile(0);
            fence(Ordering::SeqCst);
            avail.add(1).write_volatile(idx.wrapping_add(1));
            self.tx_avail = idx.wrapping_add(1);
        }
        wr(self.mmio, R_QNOTIFY, 1);
        let used = (self.txq.base + USED_OFF) as *const u16;
        let want = self.tx_avail;
        let mut spins: u64 = 0;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        while unsafe { used.add(1).read_volatile() } != want {
            spins += 1;
            if spins > 2_000_000 { break; }
        }
        let isr = rd(self.mmio, R_IACK);
        wr(self.mmio, R_IACK, isr);
        true
    }
}

#[repr(C)]
struct Desc { addr: u64, len: u32, flags: u16, next: u16 }

impl Device for VirtioNet {
    type RxToken<'a> = NetRxToken;
    type TxToken<'a> = NetTxToken<'a>;

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps
    }

    fn receive(&mut self, _t: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let mut buf = [0u8; RXBUFSZ];
        let n = self.pop_frame(&mut buf)?;
        let rx = NetRxToken { buf, len: n };
        let tx = NetTxToken { dev: self };
        Some((rx, tx))
    }

    fn transmit(&mut self, _t: Instant) -> Option<Self::TxToken<'_>> {
        Some(NetTxToken { dev: self })
    }
}

struct NetRxToken { buf: [u8; RXBUFSZ], len: usize }
impl RxToken for NetRxToken {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(mut self, f: F) -> R { f(&mut self.buf[..self.len]) }
}

/// Recompute the IPv4 TCP/UDP checksum over `frame` in place (software offload).
/// Assumes a 14-byte Ethernet header and an IPv4 packet; no-op for anything else.
fn seal_l4_checksum(frame: &mut [u8]) {
    if frame.len() < 34 { return; }
    if !(frame[12] == 0x08 && frame[13] == 0x00) { return; } // IPv4 only
    let ihl = ((frame[14] & 0x0f) as usize) * 4;
    let l4 = 14 + ihl;
    if l4 + 8 > frame.len() { return; }
    let proto = frame[23];
    let cks_off = match proto { 6 => l4 + 16, 17 => l4 + 6, _ => return };
    if cks_off + 2 > frame.len() { return; }
    let total_len = u16::from_be_bytes([frame[16], frame[17]]) as usize;
    let l4_len = total_len.saturating_sub(ihl);
    if l4_len < 8 || l4 + l4_len > frame.len() { return; }
    // Zero the field, sum pseudo-header + L4 segment, write the complement.
    frame[cks_off] = 0;
    frame[cks_off + 1] = 0;
    let mut sum: u32 = 0;
    // pseudo-header: src, dst, zero+proto, l4_len
    for i in 26..34 { // src(26..30) dst(30..34)
        // handled as 16-bit words below
        let _ = i;
    }
    sum += u16::from_be_bytes([frame[26], frame[27]]) as u32;
    sum += u16::from_be_bytes([frame[28], frame[29]]) as u32;
    sum += u16::from_be_bytes([frame[30], frame[31]]) as u32;
    sum += u16::from_be_bytes([frame[32], frame[33]]) as u32;
    sum += proto as u32;
    sum += l4_len as u32;
    let mut i = l4;
    let end = l4 + l4_len;
    while i + 1 < end {
        sum += u16::from_be_bytes([frame[i], frame[i + 1]]) as u32;
        i += 2;
    }
    if i < end { sum += (frame[i] as u32) << 8; }
    while (sum >> 16) != 0 { sum = (sum & 0xffff) + (sum >> 16); }
    let mut cks = !sum & 0xffff;
    if cks == 0 { cks = 0xffff; }
    frame[cks_off] = (cks >> 8) as u8;
    frame[cks_off + 1] = cks as u8;
}

struct NetTxToken<'a> { dev: &'a mut VirtioNet }
impl<'a> TxToken for NetTxToken<'a> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = [0u8; 1514];
        let n = core::cmp::min(len, buf.len());
        let r = f(&mut buf[..n]);
        // Re-derive the IPv4 TCP/UDP checksum over the exact bytes we are about to
        // DMA. smoltcp occasionally emits the FIRST data segment with a stale TCP
        // checksum (payload correct, checksum field wrong); recomputing here over
        // the final frame is the standard "software checksum offload" a NIC does and
        // makes every frame on the wire self-consistent. Cheap and always correct.
        seal_l4_checksum(&mut buf[..n]);
        self.dev.push_frame(&buf[..n]);
        r
    }
}

// ---- Zone loopback (internal-only) virtual IP device ------------------------
//
// Each zone gets a private loopback address 127.<p>.<q>.<r> derived from its
// capability badge label (name_hash("/z/<zone>")). A service that declares
// `net-local:<port>` listens on that private address only; the zone fragment's
// `net-publish:<ext>:<local>` mapping is the ONLY way a port becomes reachable
// on the external virtio-net interface. For a published port netstack keeps an
// external listener at <ext> and a loopback client to 127.x.y.z:<local>, and
// forwards bytes between them, so the service never learns the external port.
const LO_Q: usize = 8;
const LO_FRAME: usize = 1600;
struct IpLoop {
    bufs: [[u8; LO_FRAME]; LO_Q],
    lens: [usize; LO_Q],
    head: usize,
    tail: usize,
}
impl IpLoop {
    fn new() -> Self { IpLoop { bufs: [[0u8; LO_FRAME]; LO_Q], lens: [0; LO_Q], head: 0, tail: 0 } }
}
struct LoopRx { buf: [u8; LO_FRAME], len: usize }
struct LoopTx<'a> { dev: &'a mut IpLoop }
impl Device for IpLoop {
    type RxToken<'a> = LoopRx;
    type TxToken<'a> = LoopTx<'a>;
    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = 1500;
        caps
    }
    fn receive(&mut self, _t: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        if self.head == self.tail { return None; }
        let i = self.head;
        let len = self.lens[i];
        let mut buf = [0u8; LO_FRAME];
        buf[..len].copy_from_slice(&self.bufs[i][..len]);
        self.head = (self.head + 1) % LO_Q;
        Some((LoopRx { buf, len }, LoopTx { dev: self }))
    }
    fn transmit(&mut self, _t: Instant) -> Option<Self::TxToken<'_>> {
        if (self.tail + 1) % LO_Q == self.head { return None; }
        Some(LoopTx { dev: self })
    }
}
impl RxToken for LoopRx {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(mut self, f: F) -> R { f(&mut self.buf[..self.len]) }
}
impl<'a> TxToken for LoopTx<'a> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let n = core::cmp::min(len, LO_FRAME);
        let mut buf = [0u8; LO_FRAME];
        let r = f(&mut buf[..n]);
        let d = self.dev;
        let t = d.tail;
        d.bufs[t][..n].copy_from_slice(&buf[..n]);
        d.lens[t] = n;
        d.tail = (t + 1) % LO_Q;
        r
    }
}

/// The zone's private loopback IPv4, derived from its cap badge label. Always
/// 127.64..127.127.x.y (never 127.0.0.1), deterministic per zone.
fn zone_lo_ip(label: u64) -> [u8; 4] {
    [127, (0x40 | ((label >> 16) & 0x3f)) as u8, ((label >> 8) & 0xff) as u8, (label & 0xff) as u8]
}

// Local (loopback-only) ACL and external publish mappings from zone managers.
const NET_POLICY_LOCAL_OP: u64 = 0x7510;   // policy: allow local (label, port)
const NET_POLICY_PUBLISH_OP: u64 = 0x7511; // policy: publish (label, (ext<<16)|local)
const LACL_MAX: usize = 32;
static mut LACL: [(u64, u16); LACL_MAX] = [(0, 0); LACL_MAX];
static mut LACL_N: usize = 0;
fn lacl_allow(label: u64, port: u16) -> bool {
    if label == 0 { return false; }
    for i in 0..unsafe { LACL_N } {
        let (l, p) = unsafe { LACL[i] };
        if l == label && p == port { return true; }
    }
    false
}
fn lacl_add(label: u64, port: u16) {
    if label == 0 || port == 0 { return; }
    if lacl_allow(label, port) { return; }
    let n = unsafe { LACL_N };
    if n < LACL_MAX { unsafe { LACL[n] = (label, port); LACL_N = n + 1; } }
}
const PUB_MAX: usize = 16;
static mut PUB: [(u64, u16, u16); PUB_MAX] = [(0, 0, 0); PUB_MAX]; // (label, local, ext)
static mut PUB_N: usize = 0;
fn pub_add(label: u64, ext: u16, local: u16) {
    if label == 0 || ext == 0 || local == 0 { return; }
    for i in 0..unsafe { PUB_N } {
        let (l, lo, ex) = unsafe { PUB[i] };
        if ex == ext && (l != label || lo != local) { return; } // never steal another port
        if l == label && lo == local { return; }
    }
    if unsafe { PUB_N } < PUB_MAX {
        unsafe { PUB[PUB_N] = (label, local, ext); PUB_N += 1; }
    }
}

struct Bridge { started: bool, ext_fin: bool, lo_fin: bool }
const EMPTY_BR: Bridge = Bridge { started: false, ext_fin: false, lo_fin: false };
static mut BR: [Bridge; PUB_MAX] = [EMPTY_BR; PUB_MAX];

const TCP_BUF: usize = 8192;
const LO_BUF: usize = 4096;
const BR_BUF: usize = 2048;

struct Sess { listen: bool, port: u16, connected: bool }
static mut TST: Sess = Sess { listen: false, port: 0, connected: false };

// ---- Per-zone network isolation: multi-session TCP gateway + ACL -----------
//
// Each session's policy key is the BADGE (`label`) of the client's open-endpoint
// cap, stamped by the kernel and carried in `Request.label`. The zone manager
// forwards its `net-open-send` cap badged with the zone label and registers the
// zone's allowed ports on the policy endpoint (NET_POLICY_RECV): a policy call
// is `[op=NET_POLICY, zone_label, port]`. A session may only connect to / listen
// on a port registered for its label. No raw `net-device` is ever forwarded to a
// zone service.
const NET_POLICY_OP: u64 = 0x7501;       // policy: allow (label, port)
const NET_POLICY_QUOTA_OP: u64 = 0x7502; // policy: max concurrent connects for label (0 = unlimited)
const ACL_MAX: usize = 32;
static mut ACL: [(u64, u16); ACL_MAX] = [(0, 0); ACL_MAX];
static mut ACL_N: usize = 0;
const NETQ_MAX: usize = 16;
static mut NETQ: [(u64, u16); NETQ_MAX] = [(0, 0); NETQ_MAX];
static mut NETQ_N: usize = 0;

fn acl_allow(label: u64, port: u16) -> bool {
    if label == 0 { return false; }
    let n = unsafe { ACL_N };
    for i in 0..n {
        let (l, p) = unsafe { ACL[i] };
        if l == label && p == port { return true; }
    }
    false
}
fn acl_add(label: u64, port: u16) {
    if label == 0 || port == 0 { return; }
    if acl_allow(label, port) { return; }
    let n = unsafe { ACL_N };
    if n < ACL_MAX { unsafe { ACL[n] = (label, port); ACL_N = n + 1; } }
}
fn net_quota(label: u64) -> u16 {
    let n = unsafe { NETQ_N };
    for i in 0..n {
        let (l, q) = unsafe { NETQ[i] };
        if l == label { return q; }
    }
    0
}
fn net_quota_set(label: u64, q: u16) {
    if label == 0 { return; }
    let n = unsafe { NETQ_N };
    for i in 0..n {
        if unsafe { NETQ[i].0 } == label { unsafe { NETQ[i].1 = q; } return; }
    }
    if n < NETQ_MAX { unsafe { NETQ[n] = (label, q); NETQ_N = n + 1; } }
}

/// Per-session socket state: one TCP socket per live session. The session's
/// slot index (Request.session) is the key; smoltcp sockets are pre-allocated
/// for all MAX_SESSIONS slots so this stays allocation-free.
struct NetSess {
    live: bool,
    label: u64,
    listen_port: u16,
    connected: bool,
    /// True when this session is an outbound CONNECT (counts against the label's
    /// connection quota); false for LISTEN.
    is_conn: bool,
    /// True when this session's socket lives on the zone-loopback interface
    /// (127.x.y.z), false when it lives on the external virtio-net interface.
    local: bool,
}
static mut NSESS: [NetSess; e::MAX_SESSIONS] = [const { NetSess { live: false, label: 0, listen_port: 0, connected: false, is_conn: false, local: false } }; e::MAX_SESSIONS];

/// Count live outbound CONNECT sessions for `label` (quota accounting).
fn active_conns(label: u64) -> u16 {
    let mut n = 0u16;
    for i in 0..e::MAX_SESSIONS {
        let st = unsafe { &NSESS[i] };
        if st.live && st.is_conn && st.label == label { n += 1; }
    }
    n
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);
    let dev = match e::find_device() { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let mmio = match e::device_map(dev) { Some(b) => b, None => { e::log(BAD); e::exit(1); } };
    let rxq_s = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"scratch-page-rw.0") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let txq_s = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"scratch-page-rw.1") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let rxb_s = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"scratch-page-rw.2") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let rxq = Queue { base: e::map_shared(rxq_s).unwrap(), phys: e::shared_phys(rxq_s), last_used: 0 };
    let txq = Queue { base: e::map_shared(txq_s).unwrap(), phys: e::shared_phys(txq_s), last_used: 0 };
    let rxb_va = e::map_shared(rxb_s).unwrap();
    let rxb_pa = e::shared_phys(rxb_s);
    let mut device = match VirtioNet::init(mmio, rxq, txq, rxb_va, rxb_pa) { Some(d)=>d, None=>{ e::log(BAD); e::exit(1);} };

    let mac = EthernetAddress(device.mac);
    let mut config = Config::new(HardwareAddress::Ethernet(mac));
    config.random_seed = e::clock_millis() | 1;
    let mut iface = Interface::new(config, &mut device, now());
    iface.update_ip_addrs(|addrs| { let _ = addrs.push(IpCidr::new(IpAddress::v4(10, 0, 2, 15), 24)); });
    let _ = iface.routes_mut().add_default_ipv4_route(smoltcp::wire::Ipv4Address::new(10, 0, 2, 2));
    e::log(NET_IP);

    // ---- Per-session TCP sockets (MAX_SESSIONS slots) ----
    static mut TCP_RX: [[u8; TCP_BUF]; e::MAX_SESSIONS] = [[0u8; TCP_BUF]; e::MAX_SESSIONS];
    static mut TCP_TX: [[u8; TCP_BUF]; e::MAX_SESSIONS] = [[0u8; TCP_BUF]; e::MAX_SESSIONS];
    // Extra sockets after the per-session ones: published-port bridges (one
    // external listener + one loopback connector per PUB entry).
    let mut sockets_storage = [SocketStorage::EMPTY; e::MAX_SESSIONS + PUB_MAX];
    let mut sockets = SocketSet::new(&mut sockets_storage[..]);
    let mut handles = [smoltcp::iface::SocketHandle::default(); e::MAX_SESSIONS];
    for i in 0..e::MAX_SESSIONS {
        let rx = unsafe { &mut *core::ptr::addr_of_mut!(TCP_RX[i]) };
        let tx = unsafe { &mut *core::ptr::addr_of_mut!(TCP_TX[i]) };
        let sock = TcpSocket::new(TcpBuffer::new(&mut rx[..]), TcpBuffer::new(&mut tx[..]));
        handles[i] = sockets.add(sock);
    }
    static mut BR_ERX: [[u8; BR_BUF]; PUB_MAX] = [[0u8; BR_BUF]; PUB_MAX];
    static mut BR_ETX: [[u8; BR_BUF]; PUB_MAX] = [[0u8; BR_BUF]; PUB_MAX];
    let mut br_ext = [smoltcp::iface::SocketHandle::default(); PUB_MAX];
    for i in 0..PUB_MAX {
        let rx = unsafe { &mut *core::ptr::addr_of_mut!(BR_ERX[i]) };
        let tx = unsafe { &mut *core::ptr::addr_of_mut!(BR_ETX[i]) };
        br_ext[i] = sockets.add(TcpSocket::new(TcpBuffer::new(&mut rx[..]), TcpBuffer::new(&mut tx[..])));
    }

    // ---- Zone loopback interface (internal-only 127.x.y.z) ----
    let mut lo_dev = IpLoop::new();
    let mut lo_cfg = Config::new(HardwareAddress::Ip);
    lo_cfg.random_seed = (e::clock_millis() ^ 0x9e37_79b9) | 1;
    let mut lo_iface = Interface::new(lo_cfg, &mut lo_dev, now());
    lo_iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::Ipv4(Ipv4Cidr::new(smoltcp::wire::Ipv4Address::new(127, 0, 0, 1), 8)));
    });
    lo_iface.set_any_ip(true);
    lo_iface.routes_mut().update(|routes| {
        let _ = routes.push(Route {
            cidr: IpCidr::Ipv4(Ipv4Cidr::new(smoltcp::wire::Ipv4Address::new(127, 0, 0, 0), 8)),
            via_router: IpAddress::v4(127, 0, 0, 1),
            preferred_until: None,
            expires_at: None,
        });
    });
    static mut LO_RX: [[u8; LO_BUF]; e::MAX_SESSIONS] = [[0u8; LO_BUF]; e::MAX_SESSIONS];
    static mut LO_TX: [[u8; LO_BUF]; e::MAX_SESSIONS] = [[0u8; LO_BUF]; e::MAX_SESSIONS];
    let mut lo_storage = [SocketStorage::EMPTY; e::MAX_SESSIONS + PUB_MAX];
    let mut lo_sockets = SocketSet::new(&mut lo_storage[..]);
    let mut lo_handles = [smoltcp::iface::SocketHandle::default(); e::MAX_SESSIONS];
    for i in 0..e::MAX_SESSIONS {
        let rx = unsafe { &mut *core::ptr::addr_of_mut!(LO_RX[i]) };
        let tx = unsafe { &mut *core::ptr::addr_of_mut!(LO_TX[i]) };
        let sock = TcpSocket::new(TcpBuffer::new(&mut rx[..]), TcpBuffer::new(&mut tx[..]));
        lo_handles[i] = lo_sockets.add(sock);
    }
    static mut BR_LRX: [[u8; BR_BUF]; PUB_MAX] = [[0u8; BR_BUF]; PUB_MAX];
    static mut BR_LTX: [[u8; BR_BUF]; PUB_MAX] = [[0u8; BR_BUF]; PUB_MAX];
    let mut br_lo = [smoltcp::iface::SocketHandle::default(); PUB_MAX];
    for i in 0..PUB_MAX {
        let rx = unsafe { &mut *core::ptr::addr_of_mut!(BR_LRX[i]) };
        let tx = unsafe { &mut *core::ptr::addr_of_mut!(BR_LTX[i]) };
        br_lo[i] = lo_sockets.add(TcpSocket::new(TcpBuffer::new(&mut rx[..]), TcpBuffer::new(&mut tx[..])));
    }

    // Endpoint ordinals are DERIVED from the preset (manifest::preset::NET), not
    // hand-coded: the server side is TCP_REQ_RECV / TCP_REP_SEND.
    let req_ep = e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REQ_RECV).as_bytes());
    let rep_ep = e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REP_SEND).as_bytes());
    // Multi-session gateway OPEN endpoint + per-zone ACL policy endpoint.
    let net_open = e::endpoint_named(b"net-open-recv");
    let net_policy = e::endpoint_named(b"net-policy-recv");
    e::log(0xF030 | ((if req_ep.is_some() {1u64} else {0}) << 16) | ((if rep_ep.is_some() {1u64} else {0}) << 20));

    let mut table = match net_open {
        Some(op) => Some(e::SessionTable::new(op)),
        None => None,
    };

    e::log(READY);
    let mut polls: u64 = 0;
    loop {
        iface.poll(now(), &mut device, &mut sockets);
        lo_iface.poll(now(), &mut lo_dev, &mut lo_sockets);
        // Per-session listen re-arm + connection state tracking. A session's
        // socket lives on the zone loopback (127.x.y.z) or the external iface.
        for i in 0..e::MAX_SESSIONS {
            let st = unsafe { &mut NSESS[i] };
            if !st.live { continue; }
            if st.local {
                let s = lo_sockets.get_mut::<TcpSocket>(lo_handles[i]);
                if st.listen_port != 0 && (s.state() == TcpState::Closed || s.state() == TcpState::TimeWait) {
                    let ip = zone_lo_ip(st.label);
                    let ep = smoltcp::wire::IpListenEndpoint {
                        addr: Some(IpAddress::v4(ip[0], ip[1], ip[2], ip[3])),
                        port: st.listen_port,
                    };
                    let _ = s.listen(ep);
                }
                st.connected = s.state() == TcpState::Established;
            } else {
                let s = sockets.get_mut::<TcpSocket>(handles[i]);
                if st.listen_port != 0 && (s.state() == TcpState::Closed || s.state() == TcpState::TimeWait) {
                    let _ = s.listen(st.listen_port);
                }
                st.connected = s.state() == TcpState::Established;
            }
        }

        // Published-port bridges: external ext listener <-> loopback local
        // connector. Bytes are pumped between the two smoltcp sockets so an
        // external client reaches the zone-internal 127.x.y.z listener.
        {
            let npub = unsafe { PUB_N };
            for bi in 0..npub {
                let (label, local, ext) = unsafe { PUB[bi] };
                let es = sockets.get_mut::<TcpSocket>(br_ext[bi]);
                let ls = lo_sockets.get_mut::<TcpSocket>(br_lo[bi]);
                let st = unsafe { &mut BR[bi] };
                // Arm the external listener when idle.
                if es.state() == TcpState::Closed || es.state() == TcpState::TimeWait {
                    if es.state() != TcpState::Closed { es.abort(); }
                    let _ = es.listen(ext);
                    st.started = false;
                    st.ext_fin = false;
                    st.lo_fin = false;
                    // Reset the loopback connector for the next connection.
                    if ls.state() != TcpState::Closed { ls.abort(); }
                    continue;
                }
                // Once the external peer connects, dial the zone loopback.
                if !st.started && es.state() == TcpState::Established {
                    let ip = zone_lo_ip(label);
                    let addr = IpAddress::v4(ip[0], ip[1], ip[2], ip[3]);
                    let remote = smoltcp::wire::IpEndpoint::new(addr, local);
                    let lport = 40000 + bi as u16 * 2;
                    let lsrc = smoltcp::wire::IpListenEndpoint { addr: None, port: lport };
                    if ls.state() != TcpState::Closed { ls.abort(); }
                    let ok = ls.connect(lo_iface.context(), remote, lsrc).is_ok();
                    if ok { st.started = true; }
                }
                if !st.started { continue; }
                if ls.state() == TcpState::Closed {
                    // Connection to the zone loopback was refused/reset.
                    es.abort();
                    st.started = false; st.ext_fin = false; st.lo_fin = false;
                    continue;
                }
                // Pump bytes both ways.
                let mut tmp = [0u8; 1024];
                if es.can_recv() && ls.can_send() {
                    if let Ok(n) = es.recv_slice(&mut tmp) {
                        if n > 0 { let _ = ls.send_slice(&tmp[..n]); }
                    }
                }
                if ls.can_recv() && es.can_send() {
                    if let Ok(n) = ls.recv_slice(&mut tmp) {
                        if n > 0 { let _ = es.send_slice(&tmp[..n]); }
                    }
                }
                // Close propagation: external FIN -> close loopback TX; once the
                // loopback side is finished (Closed/TimeWait, or never connected)
                // -> close external TX after its bytes drained.
                if !es.may_recv() && !st.ext_fin && ls.may_send() {
                    ls.close();
                    st.ext_fin = true;
                }
                let lo_closed = ls.state() == TcpState::Closed || ls.state() == TcpState::TimeWait;
                if lo_closed && !st.lo_fin && es.may_send() {
                    es.close();
                    st.lo_fin = true;
                }
                // When both sides finished, reset for the next client.
                if (st.ext_fin && st.lo_fin) || (lo_closed && !es.may_send() && !es.may_recv()) {
                    es.abort(); ls.abort();
                    st.started = false; st.ext_fin = false; st.lo_fin = false;
                }
            }
        }

        // Policy endpoint: ACL registrations from zone managers.
        if let Some(pol) = net_policy {
            let mut w = [0u64; 4];
            let n = e::recvv_nb(pol, &mut w);
            if n >= 3 && w[0] == NET_POLICY_OP {
                acl_add(w[1], w[2] as u16);
                e::log(0x7504 | ((w[1] as u64 & 0xffff) << 16) | ((w[2] as u64 & 0xffff) << 32)); // POLICY_ADDED
            } else if n >= 3 && w[0] == NET_POLICY_QUOTA_OP {
                net_quota_set(w[1], w[2] as u16);
                e::log(0x7506 | ((w[1] as u64 & 0xffff) << 16) | ((w[2] as u64 & 0xffff) << 32)); // QUOTA_SET
            } else if n >= 3 && w[0] == NET_POLICY_LOCAL_OP {
                lacl_add(w[1], w[2] as u16);
            } else if n >= 3 && w[0] == NET_POLICY_PUBLISH_OP {
                let ext = ((w[2] >> 16) & 0xffff) as u16;
                let local = (w[2] & 0xffff) as u16;
                pub_add(w[1], ext, local);
            }
        }

        // Multi-session TCP gateway: accept new sessions (badge -> label).
        if let Some(t) = table.as_mut() {
            while t.accept().is_some() {}
            if let Some((idx, op, arg)) = t.poll_req(|req| {
                // I/O and state ops run on whichever socket this session holds
                // (external interface or the zone loopback interface).
                macro_rules! io_op {
                    ($s:expr) => {{
                        let s = $s;
                        match req.op {
                            x if x == e::tcp::SOP_STATE => {
                                Some(if s.state() == TcpState::Established { 1 } else { 0 })
                            }
                            x if x == e::tcp::SOP_CLOSE => {
                                s.abort();
                                unsafe {
                                    NSESS[req.session].listen_port = 0;
                                    NSESS[req.session].connected = false;
                                    NSESS[req.session].live = false;
                                    NSESS[req.session].is_conn = false;
                                }
                                Some(0)
                            }
                            x if x == 0x7416 => {
                                let was = s.state();
                                s.close();
                                Some(if was == TcpState::Established || was == TcpState::CloseWait { 1 } else { 0 })
                            }
                            x if x == e::tcp::SOP_WRITE || x == e::tcp::SOP_READ => {
                                let r = match req.data {
                                    Some(mut buf) => {
                                        let blen = buf.as_slice().len();
                                        if x == e::tcp::SOP_WRITE { do_write(s, buf.as_mut_slice(), blen) }
                                        else { do_read(s, buf.as_mut_slice(), blen) }
                                    }
                                    None => 0,
                                };
                                Some(r)
                            }
                            _ => Some(0),
                        }
                    }};
                }
                match req.op {
                    x if x == e::tcp::SOP_CONNECT => {
                        let s = &mut sockets.get_mut::<TcpSocket>(handles[req.session]);
                        let ipw = ((req.arg as u64) >> 16) as u32;
                        let port = (req.arg & 0xffff) as u16;
                        if !acl_allow(req.label, port) {
                            e::log(0x7502 | ((port as u64) << 16)); // CONNECT_DENIED
                            return Some(0);
                        }
                        // Per-zone connection quota: cap concurrent outbound
                        // CONNECT sessions per zone label (0 = unlimited).
                        let q = net_quota(req.label);
                        if q != 0 && active_conns(req.label) >= q {
                            e::log(0x7505 | ((port as u64) << 16)); // CONN_QUOTA_EXCEEDED
                            return Some(0);
                        }
                        let ip = ipw.to_le_bytes();
                        let addr = smoltcp::wire::IpAddress::v4(ip[0], ip[1], ip[2], ip[3]);
                        let remote = smoltcp::wire::IpEndpoint::new(addr, port);
                        let local = smoltcp::wire::IpListenEndpoint { addr: None, port: 49152 + req.session as u16 };
                        let ok = s.connect(iface.context(), remote, local).is_ok();
                        if ok { unsafe { NSESS[req.session].label = req.label; NSESS[req.session].live = true; NSESS[req.session].is_conn = true; NSESS[req.session].local = false; } }
                        e::log(0x7503 | ((ok as u64) << 16) | ((port as u64) << 24)); // CONNECT_ALLOWED
                        Some(if ok { 1 } else { 0 })
                    }
                    x if x == e::tcp::SOP_CONNECT_LOCAL => {
                        // Connect to another service inside the SAME zone via the
                        // zone's private loopback address (derived from the badge).
                        let s = &mut lo_sockets.get_mut::<TcpSocket>(lo_handles[req.session]);
                        let port = req.arg as u16;
                        if !lacl_allow(req.label, port) {
                            return Some(0);
                        }
                        let ip = zone_lo_ip(req.label);
                        let addr = smoltcp::wire::IpAddress::v4(ip[0], ip[1], ip[2], ip[3]);
                        let remote = smoltcp::wire::IpEndpoint::new(addr, port);
                        let local = smoltcp::wire::IpListenEndpoint { addr: None, port: 49152 + req.session as u16 };
                        let ok = s.connect(lo_iface.context(), remote, local).is_ok();
                        if ok { unsafe { NSESS[req.session].label = req.label; NSESS[req.session].live = true; NSESS[req.session].is_conn = true; NSESS[req.session].local = true; } }
                        Some(if ok { 1 } else { 0 })
                    }
                    x if x == e::tcp::SOP_LISTEN => {
                        let s = &mut sockets.get_mut::<TcpSocket>(handles[req.session]);
                        let port = req.arg as u16;
                        if !acl_allow(req.label, port) { return Some(0); }
                        unsafe { NSESS[req.session].label = req.label; NSESS[req.session].listen_port = port; NSESS[req.session].live = true; NSESS[req.session].is_conn = false; NSESS[req.session].local = false; }
                        if s.state() != TcpState::Closed { s.abort(); }
                        Some(if s.listen(port).is_ok() { 1 } else { 0 })
                    }
                    x if x == e::tcp::SOP_LISTEN_LOCAL => {
                        // Internal-only listen on the zone's private loopback
                        // address 127.x.y.z:port. Whether it is reachable from
                        // outside is decided solely by the zone's net-publish
                        // mapping (the netstack bridge), never by this service.
                        let port = req.arg as u16;
                        let label = req.label;
                        if !lacl_allow(label, port) { return Some(0); }
                        let ip = zone_lo_ip(label);
                        let s = &mut lo_sockets.get_mut::<TcpSocket>(lo_handles[req.session]);
                        unsafe { NSESS[req.session].label = label; NSESS[req.session].listen_port = port; NSESS[req.session].live = true; NSESS[req.session].is_conn = false; NSESS[req.session].local = true; }
                        if s.state() != TcpState::Closed { s.abort(); }
                        let ep = smoltcp::wire::IpListenEndpoint {
                            addr: Some(IpAddress::v4(ip[0], ip[1], ip[2], ip[3])),
                            port,
                        };
                        Some(if s.listen(ep).is_ok() { 1 } else { 0 })
                    }
                    _ => {
                        let local = unsafe { NSESS[req.session].local };
                        if local {
                            let s = &mut lo_sockets.get_mut::<TcpSocket>(lo_handles[req.session]);
                            io_op!(s)
                        } else {
                            let s = &mut sockets.get_mut::<TcpSocket>(handles[req.session]);
                            io_op!(s)
                        }
                    }
                }
            }) { let _ = (idx, op, arg); }
        }

        // Legacy single-endpoint TCP terminal (root netclient / tcpver / simplefetch).
        if let (Some(req), Some(rep)) = (req_ep, rep_ep) {
            let mut w = [0u64; 8];
            let n = e::recvv_nb(req, &mut w);
            if n > 0 {
                let op = w[0] & 0xFFFF_FFFF;
                let arg = w[0] >> 32; // length for READ/WRITE
                let s = sockets.get_mut::<TcpSocket>(handles[0]);
                if op == e::tcp::OP_OPEN {
                    let r = handle_open(s, iface.context(), &w[1..n]);
                    e::send(rep, if r {1} else {0});
                } else if op == e::tcp::OP_CLOSE {
                    s.abort();
                    unsafe { TST.listen = false; TST.connected = false; }
                    e::send(rep, 0);
                } else if op == e::tcp::OP_STATE {
                    e::send(rep, if s.state()==TcpState::Established {1} else {0});
                } else if op == e::tcp::OP_WRITE || op == e::tcp::OP_READ {
                    let cap_len = arg.max(1) as usize;
                    let r = match e::recv_buffer(cap_len) {
                        Some(mut buf) => {
                            if op == e::tcp::OP_WRITE {
                                do_write(s, buf.as_mut_slice(), arg as usize)
                            } else {
                                do_read(s, buf.as_mut_slice(), arg as usize)
                            }
                        }
                        None => 0,
                    };
                    e::send(rep, r);
                } else {
                    e::send(rep, 0);
                }
            }
        }

        polls = polls.wrapping_add(1);
        let _ = polls;
    }
}

/// Parse "listen:PORT" or "connect:IP:PORT" packed into words (little-endian
/// bytes from words[0] onward) and arm/connect the socket.
fn handle_open(s: &mut TcpSocket, cx: &mut smoltcp::iface::Context, words: &[u64]) -> bool {
    // Reassemble up to 15 spec bytes.
    let mut spec = [0u8; 40];
    let mut k = 0usize;
    for wi in 0..words.len() {
        for bi in 0..8 { if k < 31 { spec[k] = ((words[wi] >> (bi*8)) & 0xff) as u8; k += 1; } }
    }
    let spec = e::rd_cstr(&spec, 0);
    if let Some(rest) = spec.strip_prefix(b"listen:") {
        let port = parse_u16(rest).unwrap_or(0);
        if port == 0 { return false; }
        unsafe { TST.listen = true; TST.port = port; }
        // Re-arm listener even if the socket is currently in TIME_WAIT.
        if s.state() != TcpState::Closed { s.abort(); }
        s.listen(port).is_ok()
    } else if let Some(rest) = spec.strip_prefix(b"connect:") {
        // rest = "a.b.c.d:port"
        let colon = match rest.iter().position(|&c| c == b':') { Some(p)=>p, None=>return false };
        let ipb = &rest[..colon];
        let mut oct = [0u8; 4];
        let mut oi = 0; let mut cur = 0u32; let mut any = false;
        for &c in ipb.iter() {
            if c == b'.' { if oi < 4 { oct[oi] = cur as u8; } oi += 1; cur = 0; any = false; }
            else if c.is_ascii_digit() { cur = cur*10 + (c-b'0') as u32; any = true; }
        }
        if oi < 4 { oct[oi] = cur as u8; }
        let _ = any;
        let port = parse_u16(&rest[colon+1..]).unwrap_or(0);
        if port == 0 { return false; }
        let addr = smoltcp::wire::IpAddress::v4(oct[0], oct[1], oct[2], oct[3]);
        let remote = smoltcp::wire::IpEndpoint::new(addr, port);
        // smoltcp rejects local port 0; use a fixed ephemeral source port.
        let local = smoltcp::wire::IpListenEndpoint { addr: None, port: 49152 };
        s.connect(cx, remote, local).is_ok()
    } else {
        false
    }
}

fn parse_u16(b: &[u8]) -> Option<u16> {
    let mut v: u32 = 0; let mut any = false;
    for &c in b { if c.is_ascii_digit() { v = v*10 + (c-b'0') as u32; any = true; } else if any { break; } }
    if any && v <= 65535 { Some(v as u16) } else { None }
}

/// Write `n` bytes from `buf` to the socket; returns bytes queued (0 if not ready).
fn do_write(s: &mut TcpSocket, buf: &mut [u8], n: usize) -> u64 {
    if !s.may_send() { return 0; }
    let cap = s.send_capacity() - s.send_queue();
    let m = core::cmp::min(core::cmp::min(n, cap), buf.len());
    if m == 0 { return 0; }
    match s.send_slice(&buf[..m]) { Ok(w) => w as u64, _ => 0 }
}

/// Read up to `n` bytes from the socket into `buf`; returns bytes read.
fn do_read(s: &mut TcpSocket, buf: &mut [u8], n: usize) -> u64 {
    if !s.may_recv() { return 0; }
    let m = core::cmp::min(n, buf.len());
    if m == 0 { return 0; }
    if !s.can_recv() { return 0; }
    match s.recv_slice(&mut buf[..m]) { Ok(r) => r as u64, _ => 0 }
}

fn now() -> Instant { Instant::from_millis(e::clock_millis() as i64) }

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
