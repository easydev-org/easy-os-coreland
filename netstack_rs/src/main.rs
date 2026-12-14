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

use libeasyrt as e;

use smoltcp::iface::{Config, Interface, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::udp::{PacketBuffer, PacketMetadata, Socket as UdpSocket};
use smoltcp::socket::tcp::{Socket as TcpSocket, SocketBuffer as TcpBuffer, State as TcpState};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};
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
const UDP_ECHO: u64 = 0xF012;
const POLLS: u64 = 0xF013;
const TCP_ACCEPT: u64 = 0xF020;
const TCP_DATA: u64 = 0xF021;
const TCP_CLOSE: u64 = 0xF022;
static mut TCP_WAS_ESTAB: bool = false;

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

struct NetTxToken<'a> { dev: &'a mut VirtioNet }
impl<'a> TxToken for NetTxToken<'a> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = [0u8; 1514];
        let n = core::cmp::min(len, buf.len());
        let r = f(&mut buf[..n]);
        self.dev.push_frame(&buf[..n]);
        r
    }
}

const ECHO_PORT: u16 = 7;
const TCP_BUF: usize = 2048;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    let dev = match e::find_device() { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let mmio = match e::device_map(dev) { Some(b) => b, None => { e::log(BAD); e::exit(1); } };

    let rxq_s = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let txq_s = match e::find_cap_nth(e::CAP_SHAREDPAGE, 1) { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let rxb_s = match e::find_cap_nth(e::CAP_SHAREDPAGE, 2) { Some(s) => s, None => { e::log(BAD); e::exit(1); } };

    let rxq = Queue { base: match e::map_shared(rxq_s) { Some(v) => v, None => { e::log(BAD); e::exit(1); } }, phys: e::shared_phys(rxq_s), last_used: 0 };
    let txq = Queue { base: match e::map_shared(txq_s) { Some(v) => v, None => { e::log(BAD); e::exit(1); } }, phys: e::shared_phys(txq_s), last_used: 0 };
    let rxb_va = match e::map_shared(rxb_s) { Some(v) => v, None => { e::log(BAD); e::exit(1); } };
    let rxb_pa = e::shared_phys(rxb_s);

    let mut device = match VirtioNet::init(mmio, rxq, txq, rxb_va, rxb_pa) {
        Some(d) => d, None => { e::log(BAD); e::exit(1); }
    };

    let mac = EthernetAddress(device.mac);
    let mut config = Config::new(HardwareAddress::Ethernet(mac));
    config.random_seed = e::clock_millis() | 1;
    let mut iface = Interface::new(config, &mut device, now());
    iface.update_ip_addrs(|addrs| { let _ = addrs.push(IpCidr::new(IpAddress::v4(10, 0, 2, 15), 24)); });
    let _ = iface.routes_mut().add_default_ipv4_route(smoltcp::wire::Ipv4Address::new(10, 0, 2, 2));
    e::log(NET_IP);

    let mut udp_rx_meta = [PacketMetadata::EMPTY; 16];
    let mut udp_tx_meta = [PacketMetadata::EMPTY; 16];
    let mut udp_rx_payload = [0u8; 2048];
    let mut udp_tx_payload = [0u8; 2048];
    let udp_socket = UdpSocket::new(
        PacketBuffer::new(&mut udp_rx_meta[..], &mut udp_rx_payload[..]),
        PacketBuffer::new(&mut udp_tx_meta[..], &mut udp_tx_payload[..]),
    );

    let mut tcp_rx = [0u8; TCP_BUF];
    let mut tcp_tx = [0u8; TCP_BUF];
    let mut tcp_socket = TcpSocket::new(TcpBuffer::new(&mut tcp_rx[..]), TcpBuffer::new(&mut tcp_tx[..]));
    let _ = tcp_socket.listen(ECHO_PORT);

    let mut sockets_storage = [SocketStorage::EMPTY; 2];
    let mut sockets = SocketSet::new(&mut sockets_storage[..]);
    let udp_handle = sockets.add(udp_socket);
    let tcp_handle = sockets.add(tcp_socket);
    {
        let s = sockets.get_mut::<UdpSocket>(udp_handle);
        let _ = s.bind(ECHO_PORT);
    }

    e::log(READY);

    let mut polls: u64 = 0;
    loop {
        let t = now();
        iface.poll(t, &mut device, &mut sockets);

        loop {
            let s = sockets.get_mut::<UdpSocket>(udp_handle);
            if !s.can_recv() { break; }
            let mut data = [0u8; 2048];
            match s.recv_slice(&mut data) {
                Ok((n, meta)) => { let _ = s.send_slice(&data[..n], meta); e::log(UDP_ECHO | ((n as u64) << 16)); }
                Err(_) => break,
            }
        }

        {
            let s = sockets.get_mut::<TcpSocket>(tcp_handle);
            let st = s.state();
            let is_estab = st == TcpState::Established;
            // SAFETY: driver operation on hardware/guest memory the driver exclusively owns.
            let was_estab = unsafe { TCP_WAS_ESTAB };
            if is_estab && !was_estab { e::log(TCP_ACCEPT); }
            // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
            unsafe { TCP_WAS_ESTAB = is_estab; }

            // Re-arm the listener for the next connection. A short-lived echo
            // server must NOT wait out TIME_WAIT: while the socket sits in
            // TimeWait/Closing/LastAck (is_open()==true) the next SYN is refused
            // (RST). abort() drops it straight to Closed so we can re-listen now.
            match s.state() {
                TcpState::Closed => { let _ = s.listen(ECHO_PORT); }
                TcpState::TimeWait | TcpState::Closing | TcpState::LastAck | TcpState::CloseWait
                    if !s.may_recv() => { s.abort(); let _ = s.listen(ECHO_PORT); }
                _ => {}
            }

            // Echo: only move as many bytes as we can immediately enqueue, so we
            // NEVER dequeue data we cannot send (that would drop bytes and stall
            // large transfers -> the peer times out and resets). Repeat until
            // either the recv buffer is empty or the send window is full.
            if s.may_recv() {
                let mut total = 0u64;
                loop {
                    if !s.can_recv() { break; }
                    let can = s.send_capacity() - s.send_queue();
                    if can == 0 { break; }
                    let mut data = [0u8; TCP_BUF];
                    let want = core::cmp::min(can, TCP_BUF);
                    match s.recv_slice(&mut data[..want]) {
                        Ok(n) if n > 0 => {
                            total += n as u64;
                            let mut off = 0usize;
                            while off < n {
                                match s.send_slice(&data[off..n]) {
                                    Ok(w) if w > 0 => off += w,
                                    _ => break,
                                }
                            }
                        }
                        _ => break,
                    }
                }
                if total > 0 { e::log(TCP_DATA | (total << 16)); }
            } else if s.may_send() {
                // Peer half-closed and nothing left to echo: shut our half too.
                s.close();
            }
            if s.state() == TcpState::TimeWait { e::log(TCP_CLOSE); }
        }

        polls = polls.wrapping_add(1);
        if polls % 200_000 == 0 { e::log(POLLS); }
    }
}

fn now() -> Instant { Instant::from_millis(e::clock_millis() as i64) }
