//! netstack — TCP/IP stack over the shared `virtio-net` raw-frame server.
//!
//! This is a coreland mechanism service: it owns no device, no device untyped
//! and no DMA. It talks to `virtio-net` through the `IF_NET_DEV` endpoint and
//! transfers bulk payloads on the client side as seL4 Frame capabilities
//! (mapped into this server's VSpace with `Page_Map`).
//!
//! Wire protocol: `easy_svc::net` (connect/listen/state/read/write/close/
//! shutdown). Policy (per-zone ACL, port publishing, quotas) belongs to
//! userland zone managers, not here.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{ipc, net, session, startup, errno, Request};
use netstack::policy::NetPolicy;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{Socket as TcpSocket, SocketBuffer as TcpBuffer, State as TcpState};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};

const OP_INFO: u32 = 0x10;
const OP_TX: u32 = 0x11;
const OP_RX: u32 = 0x12;

#[cfg(target_arch = "riscv64")]
const SCRATCH_VA: u64 = 0x3D_4000_0000;
#[cfg(not(target_arch = "riscv64"))]
const SCRATCH_VA: u64 = 0x7000_5000_0000;
const CLOCK_VA: u64 = if cfg!(target_arch = "riscv64") { 0x23_0000_0000 } else { 0x80_2000_0000 };

const SBUF: usize = 8192;
const MAX_SOCKETS: usize = net::MAX_SOCKETS;

static mut SOCK_STORAGE: [SocketStorage<'static>; MAX_SOCKETS] =
    [const { SocketStorage::EMPTY }; MAX_SOCKETS];
static mut RX_BUFS: [[u8; SBUF]; MAX_SOCKETS] = [[0; SBUF]; MAX_SOCKETS];
static mut TX_BUFS: [[u8; SBUF]; MAX_SOCKETS] = [[0; SBUF]; MAX_SOCKETS];

fn now_ms() -> i64 {
    #[cfg(target_os = "linux")]
    { (easyrt::linux::mono_ns() / 1_000_000) as i64 }
    #[cfg(not(target_os = "linux"))]
    {
        let ns = unsafe { core::ptr::read_volatile((CLOCK_VA + 56) as *const u64) };
        (ns / 1_000_000) as i64
    }
}

fn now() -> Instant { Instant::from_millis(now_ms()) }

/// Thin client for the shared `virtio-net` server. Every call carries a Frame
/// capability (the netstack scratch frame) as an seL4 extra cap.
struct VirtioNet {
    ep: u64,
    scratch_cap: u64,
    scratch_va: *mut u8,
}

impl VirtioNet {
    unsafe fn call(&self, op: u32, words: &[u64], frame: bool) -> Result<u64, u32> {
        let caps = [self.scratch_cap];
        let m = if frame {
            ipc::call(self.ep, op as u64, words, &caps[..1])
        } else {
            ipc::call(self.ep, op as u64, words, &[])
        };
        let r = session::Reply(m.get(0));
        if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
    }
    unsafe fn mac(&self) -> [u8; 6] {
        if self.ep == 0 { return [0u8; 6]; }
        let w = self.call(OP_INFO, &[], false).unwrap_or(0);
        let mut mac = [0u8; 6];
        for i in 0..6 { mac[i] = ((w >> (i * 8)) & 0xff) as u8; }
        mac
    }
    unsafe fn tx(&self, frame: &[u8]) -> bool {
        if self.ep == 0 || self.scratch_va.is_null() { return false; }
        let n = frame.len().min(2048);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), self.scratch_va, n);
        matches!(self.call(OP_TX, &[n as u64], true), Ok(v) if v >= 0)
    }
    unsafe fn rx(&self, out: &mut [u8]) -> usize {
        if self.ep == 0 || self.scratch_va.is_null() { return 0; }
        let cap = out.len().min(2048);
        match self.call(OP_RX, &[cap as u64], true) {
            Ok(n) => {
                let n = (n as usize).min(cap).min(out.len());
                core::ptr::copy_nonoverlapping(self.scratch_va, out.as_mut_ptr(), n);
                n
            }
            Err(_) => 0,
        }
    }
}

struct Stack {
    iface: Interface,
    dev: VirtioNet,
    sockets: SocketSet<'static>,
    handles: [SocketHandle; MAX_SOCKETS],
    used: [bool; MAX_SOCKETS],
    /// Per-client (badge) ACL + concurrent-socket quota. Default allow-all.
    policy: NetPolicy,
}

impl Stack {
    fn poll(&mut self) {
        let t = now();
        self.iface.poll(t, &mut self.dev, &mut self.sockets);
    }
    fn idx(h: u64) -> Option<usize> {
        let i = h as usize;
        if i >= 1 && i <= MAX_SOCKETS { Some(i - 1) } else { None }
    }
    fn sock(&mut self, h: u64) -> Option<&mut TcpSocket<'static>> {
        let i = Self::idx(h)?;
        if !self.used[i] { return None; }
        Some(self.sockets.get_mut::<TcpSocket>(self.handles[i]))
    }
    fn alloc(&mut self) -> Option<u64> {
        for i in 0..MAX_SOCKETS {
            if !self.used[i] {
                self.used[i] = true;
                return Some((i + 1) as u64);
            }
        }
        None
    }
    fn free(&mut self, h: u64) {
        let i = h as usize;
        if i >= 1 && i <= MAX_SOCKETS {
            let s = self.sockets.get_mut::<TcpSocket>(self.handles[i - 1]);
            s.abort();
            self.used[i - 1] = false;
        }
    }

    fn handle(&mut self, req: &Request) -> session::Reply {
        match req.op {
            net::OP_IDLE => { self.poll(); session::Reply::ok(0) }
            net::OP_CONNECT => {
                let port = req.word(0) as u16;
                let ipw = req.word(1) as u32;
                let b = ipw.to_le_bytes();
                if !self.policy.allow_connect(req.badge, port, ipw) {
                    return session::Reply::err(errno::EACCES);
                }
                if !self.policy.admit(req.badge) {
                    return session::Reply::err(errno::ENOSPC);
                }
                let remote = smoltcp::wire::IpEndpoint::new(
                    IpAddress::v4(b[0], b[1], b[2], b[3]), port);
                let h = match self.alloc() { Some(h) => h, None => { self.policy.release(req.badge); return session::Reply::err(errno::ENOSPC) } };
                let local = smoltcp::wire::IpListenEndpoint { addr: None, port: 49152 + (h as u16) };
                let i = (h - 1) as usize;
                let ok = {
                    let s = self.sockets.get_mut::<TcpSocket>(self.handles[i]);
                    s.connect(self.iface.context(), remote, local).is_ok()
                };
                if !ok { self.free(h); self.policy.release(req.badge); return session::Reply::ok(0); }
                session::Reply::ok(h)
            }
            net::OP_LISTEN => {
                let port = req.word(0) as u16;
                if !self.policy.allow_listen(req.badge, port) {
                    return session::Reply::err(errno::EACCES);
                }
                if !self.policy.admit(req.badge) {
                    return session::Reply::err(errno::ENOSPC);
                }
                let h = match self.alloc() { Some(h) => h, None => { self.policy.release(req.badge); return session::Reply::err(errno::ENOSPC) } };
                let s = self.sock(h).unwrap();
                let ok = s.listen(port).is_ok();
                if !ok { self.free(h); self.policy.release(req.badge); return session::Reply::ok(0); }
                session::Reply::ok(h)
            }
            net::OP_STATE => {
                let h = req.word(0);
                match self.sock(h) {
                    Some(s) => {
                        let st = s.state();
                        let word = net::state_word(st == TcpState::Established, st == TcpState::Listen);
                        session::Reply::ok(word)
                    }
                    None => session::Reply::ok(0),
                }
            }
            net::OP_SHUTDOWN => {
                let h = req.word(0);
                if let Some(s) = self.sock(h) { s.close(); session::Reply::ok(0) }
                else { session::Reply::err(errno::EINVAL) }
            }
            net::OP_CLOSE => {
                let h = req.word(0);
                if h >= 1 && (h as usize) <= MAX_SOCKETS {
                    self.free(h);
                    self.policy.release(req.badge);
                    session::Reply::ok(0)
                } else { session::Reply::err(errno::EINVAL) }
            }
            net::OP_READ => {
                let h = req.word(0);
                let len = req.word(1) as usize;
                self.poll();
                unsafe {
                    match ipc::with_recv_frame(req, true, |va| {
                        let s = match self.sock(h) { Some(s) => s, None => return 0 };
                        let out = core::slice::from_raw_parts_mut(va, len);
                        if !s.can_recv() { return 0; }
                        match s.recv_slice(out) { Ok(n) => n as u64, Err(_) => 0 }
                    }) {
                        Some(n) if self.sock(h).is_some() => session::Reply::ok(n),
                        _ => session::Reply::err(errno::EINVAL),
                    }
                }
            }
            net::OP_WRITE => {
                let h = req.word(0);
                let len = req.word(1) as usize;
                self.poll();
                let n = unsafe {
                    match ipc::with_recv_frame(req, false, |va| {
                        let s = match self.sock(h) { Some(s) => s, None => return 0 };
                        let data = core::slice::from_raw_parts(va, len);
                        if !s.may_send() { return 0; }
                        let cap = s.send_capacity().saturating_sub(s.send_queue());
                        let m = core::cmp::min(len, cap);
                        if m == 0 { return 0; }
                        match s.send_slice(&data[..m]) { Ok(w) => w as u64, Err(_) => 0 }
                    }) {
                        Some(n) => n,
                        None => 0,
                    }
                };
                if self.sock(h).is_none() { return session::Reply::err(errno::EINVAL); }
                self.poll();
                session::Reply::ok(n)
            }
            net::OP_POLICY_SET => {
                // Policy control plane: only a caller presenting an unwrapped
                // badged endpoint cap (kernel-verified Grant) may manage policy.
                let admin_badge = req.unwrapped_badge(0);
                if admin_badge == 0 { return session::Reply::err(errno::EACCES); }
                let client = req.word(0);
                let acl = req.word(1) & 1 != 0;
                let quota = req.word(2) as u32;
                let mut rules = [netstack::policy::Rule { remote_ip: 0, port: 0, is_listen: false }; netstack::policy::MAX_RULES];
                let mut n = 0usize;
                let mut i = 3;
                while i < req.nwords && n < rules.len() {
                    rules[n] = netstack::policy::unpack_rule(req.word(i));
                    n += 1;
                    i += 1;
                }
                if self.policy.set(client, acl, quota, &rules[..n]) {
                    session::Reply::ok(0)
                } else { session::Reply::err(errno::EINVAL) }
            }
            net::OP_POLICY_GET => {
                let (active, quota, denied) = self.policy.stats(req.word(0));
                // Pack: active (16) | quota (16)<<16 | denied (32)<<32.
                session::Reply::ok((active as u64 & 0xffff)
                    | ((quota as u64 & 0xffff) << 16)
                    | ((denied & 0xffff_ffff) << 32))
            }
            _ => session::Reply::err(errno::ENOSYS),
        }
    }
}

// smoltcp Device backed by the virtio-net server.
impl Device for VirtioNet {
    type RxToken<'a> = NetRxToken where Self: 'a;
    type TxToken<'a> = NetTxToken<'a> where Self: 'a;

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps
    }

    fn receive(&mut self, _t: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let mut buf = [0u8; 2048];
        let n = unsafe { self.rx(&mut buf) };
        if n == 0 { return None; }
        Some((NetRxToken { buf, len: n }, NetTxToken { dev: self }))
    }

    fn transmit(&mut self, _t: Instant) -> Option<Self::TxToken<'_>> {
        Some(NetTxToken { dev: self })
    }
}

struct NetRxToken { buf: [u8; 2048], len: usize }
impl RxToken for NetRxToken {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(mut self, f: F) -> R { f(&mut self.buf[..self.len]) }
}

struct NetTxToken<'a> { dev: &'a mut VirtioNet }
impl<'a> TxToken for NetTxToken<'a> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = [0u8; 1514];
        let n = core::cmp::min(len, buf.len());
        let r = f(&mut buf[..n]);
        unsafe { self.dev.tx(&buf[..n]); }
        r
    }
}

fn main() -> ! {
    unsafe {
        // Startup caps (see service.rs):
        //   [0] OwnEndpoint, [1] OwnReply, [2] IF_NET_DEV (virtio-net), [3] AllocFrame(12).
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        let net_ep = startup::cap_slot(2).unwrap_or(0);
        let scratch_cap = startup::cap_slot(3).unwrap_or(0);
        if ep == 0 || rep == 0 {
            e::console_write(b"[netstack] missing caps\n");
            e::exit(1);
        }
        // The raw-frame device is optional (policy-only / host regression
        // instances can run without a NIC: all data ops return 0 bytes).
        let mut dev = if net_ep != 0 && scratch_cap != 0
            && easy_svc::caps::frame_map(scratch_cap, e::SELF_VSPACE, SCRATCH_VA, e::CAP_READ_WRITE, 0).is_ok()
        {
            VirtioNet { ep: net_ep, scratch_cap, scratch_va: SCRATCH_VA as *mut u8 }
        } else {
            VirtioNet { ep: 0, scratch_cap: 0, scratch_va: core::ptr::null_mut() }
        };
        let mac = dev.mac();
        let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
        cfg.random_seed = (now_ms() as u64) | 1;
        let mut iface = Interface::new(cfg, &mut dev, now());
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::v4(10, 0, 2, 15), 24));
        });
        let _ = iface.routes_mut().add_default_ipv4_route(Ipv4Address::new(10, 0, 2, 2));

        let mut handles = [SocketHandle::default(); MAX_SOCKETS];
        let mut sockets = {
            let storage: *mut [SocketStorage<'static>; MAX_SOCKETS] =
                core::ptr::addr_of_mut!(SOCK_STORAGE);
            let storage: &'static mut [SocketStorage<'static>; MAX_SOCKETS] = &mut *storage;
            let mut set = SocketSet::new(&mut storage[..]);
            for i in 0..MAX_SOCKETS {
                let rx: *mut [u8; SBUF] = core::ptr::addr_of_mut!(RX_BUFS[i]);
                let tx: *mut [u8; SBUF] = core::ptr::addr_of_mut!(TX_BUFS[i]);
                let rx: &'static mut [u8; SBUF] = &mut *rx;
                let tx: &'static mut [u8; SBUF] = &mut *tx;
                let sock = TcpSocket::new(
                    TcpBuffer::new(&mut rx[..]),
                    TcpBuffer::new(&mut tx[..]),
                );
                handles[i] = set.add(sock);
            }
            set
        };
        let mut stack = Stack {
            iface, dev, sockets, handles, used: [false; MAX_SOCKETS],
            policy: NetPolicy::new(),
        };

        // Main loop: poll the stack and handle one pending request per pass.
        ipc::set_recv_slot(e::SELF_CNODE, ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
        loop {
            stack.poll();
            if let Some(m) = ipc::nb_recv(ep, rep) {
                let req = session::decode(&m);
                let r = stack.handle(&req);
                if m.ncaps > 0 { session::release_recv_slot(); }
                ipc::reply(rep, 0, &[r.word()]);
            } else {
                e::yield_now();
            }
        }
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[netstack] panic\n");
    e::exit(127)
}
