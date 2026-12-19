//! zonemgr_rs — per-zone manager (zone = cap isolation + own address space + own
//! supervisor subtree; easy-os-userland#3). Not a kernel object: init copies the
//! zone's manifest fragment into a private SharedRegion granted only to us
//! ("zone-cfg"), and we spawn/reconcile/supervise the zone's services.
//!
//! Startup caps (by name):
//!   * "zone-cfg"  : SharedRegion [u64 zone_name_len][zone name pad8][fragment]
//!   * "fs-open"   : fs server OPEN endpoint (SEND) to load service ELFs
//!   * "zone-ctl"  : (optional) endpoint for dynamic requests; if absent we create
//!                   our own and tag it "zone-ctl" so our children can call us.
//!
//! Control protocol (client -> zone-ctl via e::call, reply via e::reply):
//!   word = OP | (arg << 32)
//!   OP_RECONCILE=1001 : re-read fragment, converge -> alive count
//!   OP_SPAWN=1010     : arg = path id (0=/bin/echocli2, 1=/bin/echosrv2) -> tid
//!   OP_KILL=1011      : arg = tid -> 1/0
//!   OP_STATUS=1012    : -> number of alive services (declared + dynamic)
//!   OP_DECLARE=1013   : arg = tid -> 1/0 (keeps a dynamic instance)
#![no_std]
#![no_main]
use easyrt as e;

const OP_RECONCILE: u64 = 1001; // admin only (subzone-admin)
const OP_SPAWN: u64 = 1010;
const OP_KILL: u64 = 1011;
const OP_STATUS: u64 = 1012;
const OP_DECLARE: u64 = 1013;
const OP_SUBZONE: u64 = 1014;   // admin only (subzone-admin): create a subzone
const OP_SET_QUOTA: u64 = 1015; // admin only: arg = max dynamic services (quota)
const OP_QUOTA: u64 = 1016;     // -> current dynamic quota (0 = unlimited)
const OP_UPDATE_FRAG: u64 = 1017; // admin only: arg=0, cap=SharedPage [u64 len][fragment]
const OP_ROLLBACK_FRAG: u64 = 1018; // admin only: restore the previous fragment generation
const OP_GEN: u64 = 1019;           // admin only: -> current fragment generation count
const OP_SET_MEM_QUOTA: u64 = 1020; // admin only: arg = page budget for the zone (0 = unlimited)
const OP_MEM_QUOTA: u64 = 1021;     // -> memory quota in pages
const OP_ALLOC_PAGES: u64 = 1022;   // arg = pages -> 1 / u64::MAX (quota exceeded)
const OP_FREE_PAGES: u64 = 1023;    // arg = pages -> 1
const OP_MEM_USED: u64 = 1024;      // -> pages currently allocated by the zone
// Per-zone scheduling-context quota (total CPU budget ticks per period).
const OP_SET_SC_QUOTA: u64 = 1025;  // admin only: arg = total budget ticks/period (0 = unlimited)
const OP_SC_QUOTA: u64 = 1026;      // -> SC quota
const OP_SC_USED: u64 = 1027;       // -> ticks currently allocated from the quota
const OP_ALLOC_SC: u64 = 1028;      // arg = budget ticks -> 1 / u64::MAX (quota exceeded)
const OP_FREE_SC: u64 = 1029;       // arg = budget ticks -> 1
// Per-zone network connection quota: max concurrent outbound CONNECT sessions
// for the zone (0 = unlimited). Registered with netstack on set.
const OP_SET_NET_QUOTA: u64 = 1030; // admin only: arg = max concurrent connects (0 = unlimited)
const OP_NET_QUOTA: u64 = 1031;     // -> current network quota
const SC_PERIOD: u64 = 100;
// Zone-scoped name service (plain zone-ctl endpoint; per-zone private registry).
// Wire: word0 = (name bytes up to 6, bits 16..63) | (op bits 0..15), with a cap.
const NS_REGISTER: u64 = 0x7301;
const NS_RESOLVE: u64 = 0x7302;
const NS_OK: u64 = 1;
const NS_ERR: u64 = 0;
const NS_MAX: usize = 16;
const POOL_PAGES: u64 = 512;
const SUBZONE_FRAG: &[u8] = b"/etc/zone-sub.manifest";
const SUBZONE_NAME: &[u8] = b"sub";

const UP: u64 = 0x6390;
const CFG_BAD: u64 = 0x6391;
const SPAWNED: u64 = 0x6392;
const CFG_OK: u64 = 0x6394;
const DENIED: u64 = 0x6396; // OP_DENIED (privileged op on the non-admin endpoint)

const MAX_SVC: usize = 16;
const MAX_DYN: usize = 8;

static mut TIDS: [usize; MAX_SVC] = [0; MAX_SVC];
static mut NAMES: [[u8; 32]; MAX_SVC] = [[0; 32]; MAX_SVC];
static mut NLENS: [usize; MAX_SVC] = [0; MAX_SVC];
static mut NATIVE: usize = 0;
static mut STARTED: [bool; MAX_SVC] = [false; MAX_SVC];

static mut DYN_TIDS: [usize; MAX_DYN] = [0; MAX_DYN];
static mut DYN_DECLARED: [bool; MAX_DYN] = [false; MAX_DYN];
static mut DYN_PATH: [u64; MAX_DYN] = [0; MAX_DYN];
/// Per-zone dynamic-service quota (0 = unlimited, capped at MAX_DYN). Enforced on
/// dynamic spawn; declared services are always allowed (the fragment is the
/// policy that authorizes them).
static mut DYN_QUOTA: u64 = 0;
/// The zone's active manifest fragment (copied at boot; replaced by OP_UPDATE_FRAG).
const FRAG_MAX: usize = 16384;
/// Multi-generation fragment store: a ring of GENMAX fragment generations. The
/// active generation is GEN_CUR; OP_UPDATE_FRAG pushes a new generation,
/// OP_ROLLBACK_FRAG steps back one generation (repeatable up to GEN_COUNT-1).
const GENMAX: usize = 8;
static mut FRAGS: [[u8; FRAG_MAX]; GENMAX] = [[0u8; FRAG_MAX]; GENMAX];
static mut GEN_LEN: [usize; GENMAX] = [0; GENMAX];
static mut GEN_CUR: usize = 0;
static mut GEN_COUNT: usize = 0;

fn active_frag() -> &'static [u8] {
    unsafe { &FRAGS[GEN_CUR][..GEN_LEN[GEN_CUR]] }
}
fn set_frag_slot(slot: usize, src: &[u8]) {
    let n = core::cmp::min(src.len(), FRAG_MAX);
    unsafe {
        FRAGS[slot][..n].copy_from_slice(&src[..n]);
        GEN_LEN[slot] = n;
    }
}

/// Per-zone memory quota: the manager is the zone's memory broker. Services in
/// the zone request pages from it; it carves them from the zone's untyped pool
/// and refuses requests that would exceed the zone's page budget. 0 = unlimited.
static mut MEM_POOL: usize = usize::MAX;
static mut MEM_USED: u64 = 0;   // quota accounting (alloc - free)
static mut MEM_NEXT: u64 = 0;   // bump offset into the pool (never reused)
static mut MEM_QUOTA: u64 = 0;
/// Per-zone scheduling-context quota: total CPU budget (ticks per SC_PERIOD)
/// shared by the zone's services. 0 = unlimited.
static mut SC_QUOTA: u64 = 0;
static mut SC_USED: u64 = 0;
/// Per-zone network connection quota (0 = unlimited); also pushed to netstack.
static mut NET_QUOTA: u64 = 0;

/// Map the standard zone startup page into a spawned service: argv = ["zone-svc",
/// <name>], env = ["ZONE=1", "ZONE_FS_ROOT=/z/<zone>"]. Shared by declared,
/// dynamic and respawned services so every zone service sees the same contract.
fn spawn_env(t: usize, name: &[u8], net_port: u16, local_port: bool) {
    let argv: [&[u8]; 2] = [b"zone-svc", name];
    let rl = unsafe { ZONE_RLEN };
    let root = unsafe { &ZONE_ROOT[..rl] };
    let mut env2 = [0u8; 64];
    let mut e2 = 0usize;
    for &b in b"ZONE_FS_ROOT=" { env2[e2] = b; e2 += 1; }
    for &b in root { env2[e2] = b; e2 += 1; }
    let z2: &[u8] = &env2[..e2];
    // ZONE_NAME=<zone> (what the manager read from the zone-cfg header)
    let mut env3 = [0u8; 48];
    let mut e3 = 0usize;
    for &b in b"ZONE_NAME=" { env3[e3] = b; e3 += 1; }
    let nl = unsafe { core::cmp::min(ZONE_NLEN, 32) };
    for k in 0..nl { env3[e3] = unsafe { ZONE_NAME[k] }; e3 += 1; }
    let z3: &[u8] = &env3[..e3];
    // ZONE_NET_PORT=<port> (only when the fragment declares a net-session port)
    let mut env4 = [0u8; 32];
    let mut e4 = 0usize;
    if net_port != 0 {
        if local_port {
            for &b in b"ZONE_LOCAL_PORT=" { env4[e4] = b; e4 += 1; }
        } else {
            for &b in b"ZONE_NET_PORT=" { env4[e4] = b; e4 += 1; }
        }
        let mut num = [0u8; 6];
        let mut n = 0usize;
        let mut v = net_port as u32;
        if v == 0 { num[0] = b'0'; n = 1; }
        else {
            let mut d = [0u8; 6];
            let mut k = 0usize;
            while v > 0 { d[k] = b'0' + (v % 10) as u8; v /= 10; k += 1; }
            while k > 0 { k -= 1; num[n] = d[k]; n += 1; }
        }
        for k in 0..n { env4[e4] = num[k]; e4 += 1; }
    }
    let z4: &[u8] = &env4[..e4];
    if net_port != 0 {
        let env: [&[u8]; 4] = [b"ZONE=1", z2, z3, z4];
        if let Some(sp) = e::build_startup_page(&argv, &env, &[]) {
            let _ = e::map_into(t, sp, e::STARTUP_VA);
        }
    } else {
        let env: [&[u8]; 3] = [b"ZONE=1", z2, z3];
        if let Some(sp) = e::build_startup_page(&argv, &env, &[]) {
            let _ = e::map_into(t, sp, e::STARTUP_VA);
        }
    }
}

/// Port declared by a service's `net-session:<port>` or `net-local:<port>`
/// interface in fragment `buf`: returns (port, is_local). A local port becomes
/// ZONE_LOCAL_PORT in the service env (the service only knows its internal
/// loopback port); a legacy net-session port becomes ZONE_NET_PORT.
fn net_port_of(buf: &[u8], name: &[u8]) -> (u16, bool) {
    let mut port = 0u16;
    let mut is_local = false;
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        if svc.name != name { return; }
        for k in 0..svc.ifaces.len() {
            if let Some(it) = svc.ifaces.get(k) {
                if it.ty == manifest::iface::NET_LOCAL { port = it.arg as u16; is_local = true; }
                else if it.ty == manifest::iface::NET_SESSION && !is_local { port = it.arg as u16; }
            }
        }
    });
    (port, is_local)
}

fn mem_pool_init() {
    if unsafe { MEM_POOL } != usize::MAX { return; }
    match e::untyped_create(POOL_PAGES) {
        Some(u) => unsafe { MEM_POOL = u; },
        None => { e::log(0x639C); }
    }
}

/// Allocate `pages` from the zone pool if within quota. Returns true on success.
fn mem_alloc(pages: u64) -> bool {
    if pages == 0 { return false; }
    let q = unsafe { MEM_QUOTA };
    let used = unsafe { MEM_USED };
    let next = unsafe { MEM_NEXT };
    if q != 0 && used + pages > q { e::log(0x639B); return false; } // QUOTA_EXCEEDED
    if next + pages > POOL_PAGES { e::log(0x639B); return false; }
    mem_pool_init();
    let pool = unsafe { MEM_POOL };
    if pool == usize::MAX { return false; }
    // Carve a region from the zone's untyped pool at the bump offset (the untyped
    // bitmap is per-page; freed quota is not reused in this simple allocator).
    match e::region_create_from_untyped(pool, next * 4096, pages) {
        Some(_rgn) => { unsafe { MEM_USED = used + pages; MEM_NEXT = next + pages; } true }
        None => false,
    }
}

/// Allocate `ticks` of CPU budget from the zone's SC quota. Returns true on success.
fn sc_alloc(ticks: u64) -> bool {
    if ticks == 0 { return false; }
    let q = unsafe { SC_QUOTA };
    let used = unsafe { SC_USED };
    if q != 0 && used + ticks > q { e::log(0x639D); return false; } // SC_QUOTA_EXCEEDED
    unsafe { SC_USED = used + ticks; }
    true
}

/// Apply the zone's scheduling-context quota to a freshly spawned service: the
/// per-service budget is the quota divided across the declared services (capped
/// at SC_PERIOD). If the zone has no quota, the task stays unbounded.
fn apply_sc_quota(t: usize, declared: usize) {
    let q = unsafe { SC_QUOTA };
    if q == 0 { return; }
    let n = if declared == 0 { 1 } else { declared as u64 };
    let budget = core::cmp::min(q / n, SC_PERIOD).max(1);
    let _ = e::set_sched_context(t, budget, SC_PERIOD);
}

fn dyn_alive() -> u64 {
    let mut n = 0u64;
    for i in 0..MAX_DYN { if unsafe { DYN_TIDS[i] } != 0 && e::task_alive(unsafe { DYN_TIDS[i] }) { n += 1; } }
    n
}

// Named-session endpoint registry: one endpoint per provides-name, minted once and
// reused across restarts (so re-routing a restarted service does not leak).
const REGMAX: usize = 16;
static mut REG_NAME: [[u8; 32]; REGMAX] = [[0u8; 32]; REGMAX];
static mut REG_LEN: [usize; REGMAX] = [0; REGMAX];
static mut REG_EP: [usize; REGMAX] = [usize::MAX; REGMAX];
static mut REG_N: usize = 0;

fn reg_find(name: &[u8]) -> Option<usize> {
    for i in 0..unsafe { REG_N } {
        let l = unsafe { REG_LEN[i] };
        if l == name.len() && unsafe { &REG_NAME[i][..l] } == name { return Some(i); }
    }
    None
}

/// Zone-scoped name registry: names registered by services of THIS zone only.
/// The endpoint is granted only to the zone's own services, so name resolution
/// is isolated per zone (a foreign zone cannot resolve names here).
#[derive(Clone, Copy)]
struct NsEnt { used: bool, name: u64, cap: usize }
const NS_EMPTY: NsEnt = NsEnt { used: false, name: 0, cap: usize::MAX };
static mut NS_TABLE: [NsEnt; NS_MAX] = [NS_EMPTY; NS_MAX];

fn ns_register(name: u64, cap_slot: usize) -> bool {
    unsafe {
        let mut idx: Option<usize> = None;
        for i in 0..NS_MAX { if NS_TABLE[i].used && NS_TABLE[i].name == name { idx = Some(i); break; } }
        if idx.is_none() { for i in 0..NS_MAX { if !NS_TABLE[i].used { idx = Some(i); break; } } }
        if let Some(i) = idx {
            NS_TABLE[i] = NsEnt { used: true, name, cap: cap_slot };
            e::log(0x63D2 | ((i as u64) << 16));
            true
        } else { false }
    }
}

fn ns_resolve(name: u64) -> Option<usize> {
    unsafe {
        for i in 0..NS_MAX { if NS_TABLE[i].used && NS_TABLE[i].name == name { return Some(NS_TABLE[i].cap); } }
    }
    None
}

/// Handle one zone-ns message: word0 = op | name<<16, plus a transferred cap
/// that is the caller's reply/serve endpoint. The manager always replies to that
/// endpoint (plain word for REGISTER/errors, the resolved cap for RESOLVE).
fn zone_ns_handle(w: u64) -> (u64, Option<usize>, u64) {
    let op = w & 0xffff;
    let name = w >> 16;
    let cap_slot = e::last_cap_slot();
    if cap_slot < 0 { return (NS_ERR, None, 0); }
    let reply_ep = e::cap_objid(cap_slot as usize).unwrap_or(0);
    match op {
        NS_REGISTER => {
            if ns_register(name, cap_slot as usize) { (NS_OK, None, reply_ep) } else { (NS_ERR, None, reply_ep) }
        }
        NS_RESOLVE => {
            match ns_resolve(name) {
                Some(cap) => { e::log(0x63D3 | ((name & 0xffff) << 16)); (NS_OK, Some(cap), reply_ep) }
                None => { e::log(0x63D4 | ((name & 0xffff) << 16)); (NS_ERR, None, reply_ep) }
            }
        }
        _ => (NS_ERR, None, reply_ep),
    }
}

// Tids already routed (boot + reconcile); new tids get routed exactly once.
const ROUTED_MAX: usize = 32;
static mut ROUTED_TIDS: [usize; ROUTED_MAX] = [0; ROUTED_MAX];
static mut ROUTED_N: usize = 0;
fn routed_seen(t: usize) -> bool {
    for i in 0..unsafe { ROUTED_N } { if unsafe { ROUTED_TIDS[i] } == t { return true; } }
    false
}
fn routed_add(t: usize) {
    let n = unsafe { ROUTED_N };
    if n < ROUTED_MAX { unsafe { ROUTED_TIDS[n] = t; ROUTED_N = n + 1; } }
}

static mut FS_OPEN: u64 = 0;
static mut NET_OPEN: u64 = 0;    // "net-open-send" endpoint (send to netstack session OPEN)
static mut NET_POLICY: u64 = 0;  // "net-policy-send" endpoint (send ACL to netstack)
/// This zone's name (read from zone-cfg header) and its private fs root path
/// "/z/<name>" (the manager badges its fs-open cap with name_hash(root) so the
/// fs server binds every session to this root).
static mut ZONE_NAME: [u8; 32] = [0; 32];
static mut ZONE_NLEN: usize = 0;
static mut ZONE_ROOT: [u8; 48] = [0; 48];
static mut ZONE_RLEN: usize = 0;
static mut FS_SESS: Option<e::FsSession> = None;
static mut NOTIF: usize = 0;

fn load_from_fs(path: &[u8]) -> Option<&'static [u8]> {
    let r = unsafe {
        if FS_SESS.is_none() && FS_OPEN != 0 { FS_SESS = e::FsSession::open(FS_OPEN); }
        (*core::ptr::addr_of!(FS_SESS)).as_ref()
    }?;
    let (buf, len) = r.read_all(path)?;
    let base = buf.base();
    core::mem::forget(buf);
    Some(e::slice_at(base, len))
}

/// The zone's per-session policy label: name_hash("/z/<zone>"), the same value
/// used as the fs root badge. netstack's ACL keys on this label.
fn zone_label() -> u64 {
    let rl = unsafe { ZONE_RLEN };
    if rl == 0 { return 0; }
    let root = unsafe { &ZONE_ROOT[..rl] };
    e::name_hash(root)
}

fn find_tid(name: &[u8], n: usize) -> Option<usize> {
    let mut i = 0usize;
    while i < n {
        let l = unsafe { NLENS[i] };
        if l == name.len() && unsafe { &NAMES[i][..l] == name } { return Some(unsafe { TIDS[i] }); }
        i += 1;
    }
    None
}

/// Route named sessions for ONE running service `idx`: providers get RECV on a
/// registry endpoint (minted once per provides-name), consumers get SEND. A
/// "zone::name" want is an explicit cross-zone edge: init granted the manager a
/// cap named "name"; forward it to the consumer.
fn route_one(buf: &[u8], tids: &[usize; MAX_SVC], n: usize, idx: usize) {
    let t = tids[idx];
    if t == 0 { return; }
    let my_name = unsafe { &NAMES[idx][..NLENS[idx]] };
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        if svc.name != my_name { return; }
        for k in 0..svc.provides.len() {
            let nm = match svc.provides.get(k) { Some(x) => x, None => continue };
            if nm.len() > 32 { continue; }
            let ri = match reg_find(nm) {
                Some(i) => i,
                None => {
                    let rn = unsafe { REG_N };
                    if rn >= REGMAX { continue; }
                    let ep = match e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
                        Some(s) => s, None => continue,
                    };
                    unsafe {
                        let l = nm.len(); REG_NAME[rn][..l].copy_from_slice(nm); REG_LEN[rn] = l;
                        REG_EP[rn] = ep; REG_N = rn + 1;
                    }
                    rn
                }
            };
            let ep = unsafe { REG_EP[ri] };
            let _ = e::cap_mint_at(ep, t, e::named_slot(nm), e::CAP_RECV | e::CAP_GRANT, 0);
        }
        // Privileged manager ops (reconcile/subzone) require the service to declare
        // the subzone-admin interface in the zone fragment; grant it the admin ep.
        let mut is_admin = false;
        for k in 0..svc.ifaces.len() {
            if let Some(it) = svc.ifaces.get(k) {
                if it.ty == manifest::iface::SUBZONE_ADMIN { is_admin = true; }
            }
        }
        if is_admin {
            if let Some(adm) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-admin-ctl") {
                let _ = e::cap_mint_at(adm, t, e::named_slot(b"zone-admin-ctl"), e::CAP_SEND, 0);
            }
        }
        // Per-zone device/resource caps: a service that declares a device or
        // shared-buffer interface gets it ONLY if this zone's manager was granted
        // that cap by init (i.e. the manifest authorized the zone). The manager
        // never mints devices; it can only forward what it holds. A service asking
        // for a resource the zone does not have is denied (0x63DA).
        for k in 0..svc.ifaces.len() {
            if let Some(it) = svc.ifaces.get(k) {
                if it.ty == manifest::iface::FS_OPEN_SEND {
                    // Per-zone fs view: forward our fs-open cap BADGED with
                    // name_hash("/z/<zone>"). The fs server keys the session root
                    // off the badge (kernel-stamped), so the service cannot pick
                    // another zone's root.
                    if let Some(fs_slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"fs-open-send") {
                        let root = unsafe { &ZONE_ROOT[..ZONE_RLEN] };
                        let h = e::name_hash(root);
                        // SEND only (NO GRANT): a service must not re-mint with another zone's badge.
                        let _ = e::cap_mint_at(fs_slot, t, e::named_slot(b"fs-open-send"), e::CAP_SEND, h);
                    } else {
                        e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                    }
                    continue;
                }
                if it.ty == manifest::iface::NET_SESSION {
                    // Per-zone TCP session cap: forward our net-open-send cap
                    // BADGED with the zone label; register (label, port) with
                    // netstack's ACL. arg = allowed port (0 = no allowed ports).
                    let port = it.arg as u16;
                    let label = zone_label();
                    if label != 0 && port != 0 {
                        let pol = unsafe { NET_POLICY };
                        if pol != 0 {
                            e::sendv(pol, &[0x7501, label, port as u64]);
                        }
                        if let Some(slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"net-open-send") {
                            let _ = e::cap_mint_at(slot, t, e::named_slot(b"net-open-send"), e::CAP_SEND, label);
                        } else {
                            e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                        }
                    } else {
                        e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                    }
                    continue;
                }
                if it.ty == manifest::iface::NET_LOCAL {
                    // Zone-internal loopback port: forward our net-open-send cap
                    // BADGED with the zone label and register (label, port) as a
                    // LOOPBACK-only allowance with netstack. The service can only
                    // reach 127.x.y.z:<port>; exposure externally is decided by
                    // the fragment's net-publish entry, never by the service.
                    let port = it.arg as u16;
                    let label = zone_label();
                    if label != 0 && port != 0 {
                        let pol = unsafe { NET_POLICY };
                        if pol != 0 {
                            e::sendv(pol, &[0x7510, label, port as u64]);
                        }
                        if let Some(slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"net-open-send") {
                            let _ = e::cap_mint_at(slot, t, e::named_slot(b"net-open-send"), e::CAP_SEND, label);
                        } else {
                            e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                        }
                    } else {
                        e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                    }
                    continue;
                }
                // NET_DEVICE is never forwarded to a zone service: zones use
                // per-zone NET_SESSION instead (raw device = no isolation).
                if it.ty == manifest::iface::NET_DEVICE {
                    e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16));
                    continue;
                }
                let (kind_tag, nm): (u64, &[u8]) = match it.ty {
                    manifest::iface::BLK_DATA_RW => (e::CAP_SHAREDPAGE, b"blk-data"),
                    manifest::iface::DISK_REGION => (e::CAP_REGION, b"disk-region"),
                    manifest::iface::GUEST_RAM_REGION => (e::CAP_REGION, b"guest-ram-region"),
                    _ => continue,
                };
                let mut fwd = e::cap_slot_named(kind_tag, nm);
                if fwd.is_none() && kind_tag == e::CAP_SHAREDPAGE {
                    // blk-data may be a SharedRegion on some boot paths.
                    fwd = e::cap_slot_named(e::CAP_REGION, nm);
                }
                match fwd {
                    Some(slot) => { let _ = e::cap_mint_at(slot, t, e::named_slot(nm), e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0); }
                    None => { e::log(0x63DA | ((it.ty as u64 & 0xffff) << 16)); }
                }
            }
        }
        // Zone-scoped nameserver: every service in this zone gets SEND on the
        // zone's private NS endpoint (services in other zones never receive it).
        if let Some(ns) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ns") {
            let _ = e::cap_mint_at(ns, t, e::named_slot(b"zone-ns"), e::CAP_SEND, 0);
        }
        for k in 0..svc.wants.len() {
            let want = match svc.wants.get(k) { Some(x) => x, None => continue };
            let mut is_edge = false; let mut i = 0usize;
            while i + 1 < want.len() { if want[i] == b':' && want[i + 1] == b':' { is_edge = true; break; } i += 1; }
            if is_edge {
                let name = &want[i + 2..];
                if let Some(slot) = e::cap_slot_named(0, name) {
                    let _ = e::cap_mint_at(slot, t, e::named_slot(name), e::CAP_SEND, 0);
                } else { e::log(0xEF2F | ((k as u64 & 0xffff) << 16)); }
                continue;
            }
            match reg_find(want) {
                Some(ri) => { let ep = unsafe { REG_EP[ri] }; let _ = e::cap_mint_at(ep, t, e::named_slot(want), e::CAP_SEND, 0); }
                None => { e::log(0xEF2F | ((k as u64 & 0xffff) << 16)); }
            }
        }
    });
    let _ = n;
}

/// Register the zone fragment's declarative publish mappings with netstack:
/// every service in the active fragment that declares NET_PUBLISH with
/// arg = (ext_port << 16) | local_port publishes that one external port. The
/// mapping belongs to the zone fragment (policy), not to the internal service.
fn apply_publish(buf: &[u8]) {
    let label = zone_label();
    let pol = unsafe { NET_POLICY };
    if label == 0 || pol == 0 { return; }
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        for k in 0..svc.ifaces.len() {
            if let Some(it) = svc.ifaces.get(k) {
                if it.ty == manifest::iface::NET_PUBLISH {
                    let ext = ((it.arg >> 16) & 0xffff) as u16;
                    let local = (it.arg & 0xffff) as u16;
                    if ext != 0 && local != 0 {
                        e::sendv(pol, &[0x7511, label, ((ext as u64) << 16) | local as u64]);
                        e::log(0x63E0 | ((ext as u64 & 0xffff) << 16) | ((local as u64 & 0xffff) << 32));
                    }
                }
            }
        }
    });
}

/// Route every service whose tid has not been routed yet (newly spawned or
/// restarted). Idempotent across reconcile passes.
fn route_new(buf: &[u8], tids: &[usize; MAX_SVC], n: usize) {
    let mut i = 0usize;
    while i < n {
        let t = tids[i];
        if t != 0 && !routed_seen(t) {
            route_one(buf, tids, n, i);
            routed_add(t);
        }
        i += 1;
    }
}

/// Reconcile the zone's declared services against fragment `buf`.
fn reconcile(buf: &[u8]) -> usize {
    let mut want_names = [[0u8; 32]; MAX_SVC];
    let mut want_lens = [0usize; MAX_SVC];
    let mut want_paths = [[0u8; 40]; MAX_SVC];
    let mut want_plens = [0usize; MAX_SVC];
    let mut nd = 0usize;
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        if nd >= MAX_SVC { return; }
        let l = core::cmp::min(svc.name.len(), 32);
        want_names[nd][..l].copy_from_slice(&svc.name[..l]); want_lens[nd] = l;
        let p = if svc.path.is_empty() { svc.name } else { svc.path };
        let pl = core::cmp::min(p.len(), 40);
        want_paths[nd][..pl].copy_from_slice(&p[..pl]); want_plens[nd] = pl;
        nd += 1;
    });
    // 1) kill services no longer declared
    let mut i = 0usize;
    while i < unsafe { NATIVE } {
        let l = unsafe { NLENS[i] };
        let name = unsafe { &NAMES[i][..l] };
        let mut keep = false;
        for d in 0..nd {
            if want_lens[d] == l && &want_names[d][..l] == name { keep = true; break; }
        }
        if !keep {
            let t = unsafe { TIDS[i] };
            let _ = e::task_kill(t);
            let last = unsafe { NATIVE } - 1;
            unsafe {
                TIDS[i] = TIDS[last]; NAMES[i] = NAMES[last]; NLENS[i] = NLENS[last];
                STARTED[i] = STARTED[last];
                NATIVE -= 1;
            }
            continue;
        }
        i += 1;
    }
    // 2) spawn missing
    for d in 0..nd {
        let name = &want_names[d][..want_lens[d]];
        let mut running = false;
        let mut j = 0usize;
        while j < unsafe { NATIVE } {
            let l = unsafe { NLENS[j] };
            if l == want_lens[d] && unsafe { &NAMES[j][..l] } == name
                && unsafe { TIDS[j] } != 0 && e::task_alive(unsafe { TIDS[j] }) {
                running = true; break;
            }
            j += 1;
        }
        if running { continue; }
        let path = &want_paths[d][..want_plens[d]];
        if let Some(img) = load_from_fs(path) {
            if let Some(t) = e::spawn_suspended(img) {
                let _ = e::set_fault_endpoint(t, Some(unsafe { NOTIF }));
                if let Some(cs) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ctl") {
                    let _ = e::cap_mint_at(cs, t, e::named_slot(b"zone-ctl"), e::CAP_SEND, 0);
                }
                // Per-zone SC quota: give the service a bounded CPU budget.
                apply_sc_quota(t, nd);
                // Zone argv/env startup channel (shared contract with dynamic).
                let (np, nl) = net_port_of(buf, name);
                spawn_env(t, name, np, nl);
                let s = unsafe { NATIVE };
                if s < MAX_SVC {
                    unsafe {
                        TIDS[s] = t; NAMES[s] = want_names[d]; NLENS[s] = want_lens[d];
                        STARTED[s] = false;
                        NATIVE += 1;
                    }
                    e::log(SPAWNED | ((s as u64) << 16));
                }
            }
        }
    }
    // 3) route named sessions for new/restarted services, then start any
    // not-yet-started declared service.
    route_new(buf, unsafe { &*core::ptr::addr_of!(TIDS) }, unsafe { NATIVE });
    let mut j = 0usize;
    while j < unsafe { NATIVE } {
        if unsafe { !STARTED[j] } {
            let t = unsafe { TIDS[j] };
            if t != 0 { let _ = e::start_task(t); }
            unsafe { STARTED[j] = true; }
        }
        j += 1;
    }
    unsafe { NATIVE }
}

fn dyn_spawn(path_id: u64) -> u64 {
    let q = unsafe { DYN_QUOTA };
    if q != 0 && dyn_alive() >= q { e::log(0x6397); return u64::MAX; } // QUOTA_EXCEEDED
    let path: &[u8] = match path_id { 1 => b"/bin/sleepy", _ => b"/bin/echocli2" };
    let img = match load_from_fs(path) { Some(i) => i, None => { return u64::MAX; } };
    let t = match e::spawn_suspended(img) { Some(t) => t, None => { return u64::MAX; } };
    let _ = e::set_fault_endpoint(t, Some(unsafe { NOTIF }));
    if let Some(cs) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ctl") {
        let _ = e::cap_mint_at(cs, t, e::named_slot(b"zone-ctl"), e::CAP_SEND, 0);
    }
    // Same startup channel + SC bound as declared services.
    apply_sc_quota(t, 1);
    spawn_env(t, b"dyn", 0, false);
    // Dynamic instance: starts immediately. It is NOT in the fragment; it lives
    // until killed or the manager exits (kernel subtree kill).
    let _ = e::start_task(t);
    let mut slot = None;
    for i in 0..MAX_DYN { if unsafe { DYN_TIDS[i] } == 0 { slot = Some(i); break; } }
    if let Some(i) = slot { unsafe { DYN_TIDS[i] = t; DYN_DECLARED[i] = false; DYN_PATH[i] = path_id; } }
    t as u64
}

fn dyn_kill(tid: u64) -> u64 {
    for i in 0..MAX_DYN {
        if unsafe { DYN_TIDS[i] } as u64 == tid {
            let _ = e::task_kill(tid as usize);
            unsafe { DYN_TIDS[i] = 0; DYN_DECLARED[i] = false; }
            return 1;
        }
    }
    // Also allow killing a declared service by tid (reconcile will respawn it).
    for i in 0..unsafe { NATIVE } {
        if unsafe { TIDS[i] } as u64 == tid {
            let _ = e::task_kill(tid as usize);
            return 1;
        }
    }
    0
}

/// Respawn declared dynamic instances that died (reconcile convergence).
fn reconcile_dynamics() {
    for i in 0..MAX_DYN {
        let t = unsafe { DYN_TIDS[i] };
        if t != 0 && unsafe { DYN_DECLARED[i] } && !e::task_alive(t) {
            let pid = unsafe { DYN_PATH[i] };
            let path: &[u8] = match pid { 1 => b"/bin/sleepy", _ => b"/bin/echocli2" };
            if let Some(img) = load_from_fs(path) {
                if let Some(nt) = e::spawn_suspended(img) {
                    let _ = e::set_fault_endpoint(nt, Some(unsafe { NOTIF }));
                    if let Some(cs) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ctl") {
                        let _ = e::cap_mint_at(cs, nt, e::named_slot(b"zone-ctl"), e::CAP_SEND, 0);
                    }
                    apply_sc_quota(nt, 1);
                    spawn_env(nt, b"dyn", 0, false);
                    let _ = e::start_task(nt);
                    unsafe { DYN_TIDS[i] = nt; }
                }
            }
        }
    }
}

// ---- Subzones -------------------------------------------------------------
// A subzone is a child zone-manager spawned by THIS manager. It gets its own
// private zone-cfg region (the fragment from the VFS) and our fs-open cap, so it
// can load its services; its services are its children, so killing it reclaims
// the whole subzone (kernel subtree-kill). It gets NO other caps from us — in
// particular it cannot reach our zone's services or the root zone.
static mut SUB_TIDS: [usize; 4] = [0; 4];
static mut SUB_N: usize = 0;

fn create_subzone() -> u64 {
    let img = match load_from_fs(b"/bin/zonemgr") { Some(i) => i, None => { e::log(0x63E1); return u64::MAX; } };
    let frag = match load_from_fs(SUBZONE_FRAG) { Some(f) => f, None => { e::log(0x63E2); return u64::MAX; } };
    if frag.len() > 60000 { e::log(0x63E3); return u64::MAX; }
    let nlen = SUBZONE_NAME.len();
    let hdr = 8 + ((nlen + 7) & !7);
    let pages = ((frag.len() + hdr + 8 + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => { e::log(0x63E4); return u64::MAX; } };
    let va = match e::region_map(rgn) { Some(v) => v, None => { e::log(0x63E5); return u64::MAX; } };
    unsafe {
        let p = va as *mut u8;
        e::wr_u64(e::slice_at_mut(va, 8), 0, nlen as u64);
        for k in 0..nlen { *p.add(8 + k) = SUBZONE_NAME[k]; }
        e::wr_u64(e::slice_at_mut(va + hdr, 8), 0, frag.len() as u64);
        let f = (va + hdr + 8) as *mut u8;
        for k in 0..frag.len() { *f.add(k) = frag[k]; }
    }
    let t = match e::spawn_suspended(img) { Some(t) => t, None => { e::log(0x63E6); return u64::MAX; } };
    let _ = e::set_fault_endpoint(t, Some(unsafe { NOTIF }));
    let _ = e::cap_mint_at(rgn, t, e::named_slot(b"zone-cfg"), e::CAP_READ | e::CAP_WRITE, 0);
    // Forward our fs-open cap so the subzone manager can load its services.
    if let Some(fs_slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"fs-open-send") {
        let _ = e::cap_mint_at(fs_slot, t, e::named_slot(b"fs-open-send"), e::CAP_SEND | e::CAP_GRANT, 0);
    }
    if let Some(net_slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"net-open-send") {
        let _ = e::cap_mint_at(net_slot, t, e::named_slot(b"net-open-send"), e::CAP_SEND | e::CAP_GRANT, 0);
    }
    if let Some(pol_slot) = e::cap_slot_named(e::CAP_ENDPOINT, b"net-policy-send") {
        let _ = e::cap_mint_at(pol_slot, t, e::named_slot(b"net-policy-send"), e::CAP_SEND, 0);
    }
    let _ = e::start_task(t);
    let n = unsafe { SUB_N };
    if n < 4 { unsafe { SUB_TIDS[n] = t; SUB_N = n + 1; } }
    t as u64
}

/// Replace the zone's active fragment from a SharedPage cap delivered with the
/// admin call: [u64 frag_len][fragment]. Converges immediately. Returns the new
/// alive count, or u64::MAX on a bad/missing page.
fn update_fragment() -> u64 {
    let slot = e::last_cap_slot();
    if slot < 0 { return u64::MAX; }
    let va = match e::map_shared(slot as usize) { Some(v) => v, None => return u64::MAX };
    let len = unsafe { core::ptr::read_unaligned(va as *const u64) } as usize;
    if len == 0 || len > FRAG_MAX { e::log(0x6399); return u64::MAX; }
    let src = unsafe { e::slice_at(va + 8, len) };
    // Push a new generation (ring); drop the oldest if the ring is full.
    let next = unsafe {
        let n = (GEN_CUR + 1) % GENMAX;
        if GEN_COUNT < GENMAX { GEN_COUNT += 1; }
        GEN_CUR = n;
        n
    };
    set_frag_slot(next, src);
    e::log(0x6398 | ((len as u64 & 0xffff) << 16)); // FRAG_UPDATED len
    apply_publish(active_frag());
    reconcile_dynamics();
    reconcile(active_frag()) as u64
}

/// Step back one generation and converge (repeatable). Returns the new alive
/// count, or u64::MAX if there is no previous generation.
fn rollback_fragment() -> u64 {
    if unsafe { GEN_COUNT } < 2 { return u64::MAX; }
    unsafe {
        GEN_CUR = (GEN_CUR + GENMAX - 1) % GENMAX;
        GEN_COUNT -= 1;
    }
    let len = unsafe { GEN_LEN[GEN_CUR] };
    e::log(0x639A | ((len as u64 & 0xffff) << 16)); // FRAG_ROLLED_BACK len
    apply_publish(active_frag());
    reconcile_dynamics();
    reconcile(active_frag()) as u64
}

fn alive_count() -> u64 {
    let mut alive = 0u64;
    for i in 0..unsafe { NATIVE } {
        if e::task_alive(unsafe { TIDS[i] }) { alive += 1; }
    }
    for i in 0..MAX_DYN {
        if unsafe { DYN_TIDS[i] } != 0 && e::task_alive(unsafe { DYN_TIDS[i] }) { alive += 1; }
    }
    alive
}

fn main() -> ! {
    e::log(UP);
    unsafe {
        FS_OPEN = e::endpoint_named(b"fs-open-send").unwrap_or(0);
        NET_OPEN = e::endpoint_named(b"net-open-send").unwrap_or(0);
        NET_POLICY = e::endpoint_named(b"net-policy-send").unwrap_or(0);
        // seL4 fault endpoint: faults deliver with the faulting tid as badge.
        NOTIF = e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT).unwrap_or(0);
    }
    // Read the zone-cfg region: [u64 name_len][zone name pad8][fragment]
    let rgn = match e::cap_slot_named(e::CAP_REGION, b"zone-cfg") {
        Some(s) => s, None => { e::log(CFG_BAD | (1 << 16)); e::exit(1); }
    };
    let base = match e::region_map(rgn) { Some(v) => v, None => { e::log(CFG_BAD | (2 << 16)); e::exit(1); } };
    let zlen = unsafe { core::ptr::read_unaligned(base as *const u64) } as usize;
    let zpad = (zlen + 7) & !7;
    unsafe {
        let n = core::cmp::min(zlen, 32);
        ZONE_NLEN = n;
        let src = (base + 8) as *const u8;
        for k in 0..n { ZONE_NAME[k] = *src.add(k); }
        // root path = "/z/" + zone name (truncated to 44 bytes)
        ZONE_ROOT[0] = b'/'; ZONE_ROOT[1] = b'z'; ZONE_ROOT[2] = b'/';
        let rn = core::cmp::min(n, 44);
        for k in 0..rn { ZONE_ROOT[3 + k] = ZONE_NAME[k]; }
        ZONE_RLEN = 3 + rn;
    }
    let flen = unsafe { core::ptr::read_unaligned((base + 8 + zpad) as *const u64) } as usize;
    if flen > FRAG_MAX { e::log(CFG_BAD | (3 << 16)); e::exit(1); }
    {
        let src = unsafe { e::slice_at(base + 8 + zpad + 8, flen) };
        set_frag_slot(0, src);
        unsafe { GEN_CUR = 0; GEN_COUNT = 1; }
    }
    e::log(CFG_OK | ((zlen as u64) << 16));
    apply_publish(active_frag());

    // Control endpoints. "zone-ctl" = plain per-zone ops (spawn/kill/status/declare),
    // forwarded to every service in the zone. "zone-admin-ctl" = privileged ops
    // (reconcile/subzone), granted ONLY to services declaring subzone-admin.
    let ctl = match e::endpoint_named(b"zone-ctl") {
        Some(x) => x,
        None => match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
            Some(slot) => {
                let _ = e::cap_mint_at(slot, e::self_tid() as usize, e::named_slot(b"zone-ctl"), e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, 0);
                e::cap_objid(slot).unwrap_or(0)
            }
            None => 0,
        },
    };
    let ns = match e::endpoint_named(b"zone-ns") {
        Some(x) => x,
        None => match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
            Some(slot) => {
                let _ = e::cap_mint_at(slot, e::self_tid() as usize, e::named_slot(b"zone-ns"), e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, 0);
                e::cap_objid(slot).unwrap_or(0)
            }
            None => 0,
        },
    };
    let adm = match e::endpoint_named(b"zone-admin-ctl") {
        Some(x) => x,
        None => match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
            Some(slot) => {
                let _ = e::cap_mint_at(slot, e::self_tid() as usize, e::named_slot(b"zone-admin-ctl"), e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, 0);
                e::cap_objid(slot).unwrap_or(0)
            }
            None => 0,
        },
    };
    let n = reconcile(active_frag());
    e::log(0x6395 | ((n as u64) << 16));
    loop {
        // Non-blocking poll of both endpoints so a blocked recv on one cannot
        // starve the other.
        let mut w = [0u64; 1];
        if adm != 0 && e::recvv_nb(adm, &mut w) > 0 {
            let op = w[0] & 0xffff_ffff;
            let arg = w[0] >> 32;
            let r = match op {
                OP_RECONCILE => { reconcile_dynamics(); reconcile(active_frag()) as u64 }
                OP_SUBZONE => create_subzone(),
                OP_SET_QUOTA => { unsafe { DYN_QUOTA = core::cmp::min(arg, MAX_DYN as u64); } 1 }
                OP_QUOTA => unsafe { DYN_QUOTA },
                OP_UPDATE_FRAG => update_fragment(),
                OP_ROLLBACK_FRAG => rollback_fragment(),
                OP_GEN => unsafe { GEN_COUNT as u64 },
                OP_SET_NET_QUOTA => {
                    unsafe { NET_QUOTA = arg; }
                    let pol = unsafe { NET_POLICY };
                    let label = zone_label();
                    if pol != 0 && label != 0 { e::sendv(pol, &[0x7502, label, arg]); }
                    1
                }
                OP_NET_QUOTA => unsafe { NET_QUOTA },
                OP_SET_SC_QUOTA => { unsafe { SC_QUOTA = arg; } 1 }
                OP_SC_QUOTA => unsafe { SC_QUOTA },
                OP_SC_USED => unsafe { SC_USED },
                OP_ALLOC_SC => if sc_alloc(arg) { 1 } else { u64::MAX },
                OP_FREE_SC => {
                    let used = unsafe { SC_USED };
                    unsafe { SC_USED = used.saturating_sub(arg); }
                    1
                }
                OP_SET_MEM_QUOTA => { unsafe { MEM_QUOTA = arg; } 1 }
                OP_MEM_QUOTA => unsafe { MEM_QUOTA },
                OP_ALLOC_PAGES => if mem_alloc(arg) { 1 } else { u64::MAX },
                OP_FREE_PAGES => {
                    let used = unsafe { MEM_USED };
                    unsafe { MEM_USED = used.saturating_sub(arg); }
                    1
                }
                OP_MEM_USED => unsafe { MEM_USED },
                _ => u64::MAX,
            };
            let _ = e::reply(r);
            continue;
        }
        if ns != 0 && e::recvv_nb(ns, &mut w) > 0 {
            let (r, cap, reply_ep) = zone_ns_handle(w[0]);
            if reply_ep != 0 {
                match cap {
                    Some(c) => { e::send_cap(reply_ep, r, c); }
                    None => { e::send(reply_ep, r); }
                }
            }
            continue;
        }
        if ctl != 0 && e::recvv_nb(ctl, &mut w) > 0 {
            let op = w[0] & 0xffff_ffff;
            let arg = w[0] >> 32;
            let r = match op {
                OP_SPAWN => dyn_spawn(arg),
                OP_KILL => dyn_kill(arg),
                OP_STATUS => alive_count(),
                OP_DECLARE => {
                    let mut ok = 0u64;
                    for i in 0..MAX_DYN {
                        if unsafe { DYN_TIDS[i] } as u64 == arg { unsafe { DYN_DECLARED[i] = true; } ok = 1; }
                    }
                    ok
                }
                OP_RECONCILE | OP_SUBZONE | OP_SET_QUOTA | OP_QUOTA | OP_UPDATE_FRAG | OP_ROLLBACK_FRAG | OP_GEN
                | OP_SET_MEM_QUOTA | OP_MEM_QUOTA | OP_ALLOC_PAGES | OP_FREE_PAGES | OP_MEM_USED
                | OP_SET_SC_QUOTA | OP_SC_QUOTA | OP_SC_USED | OP_ALLOC_SC | OP_FREE_SC
                | OP_SET_NET_QUOTA | OP_NET_QUOTA => { e::log(DENIED); u64::MAX }
                _ => u64::MAX,
            };
            let _ = e::reply(r);
            continue;
        }
        // Drain fault-endpoint notifications: kill the faulting task so the
        // reconcile pass respawns it (badge = faulting tid).
        let fid = unsafe { NOTIF };
        if fid != 0 {
            let fid_ep = e::cap_objid(fid).unwrap_or(0);
            loop {
                let mut fw = [0u64; 4];
                if e::recvv_nb(fid_ep, &mut fw) == 0 { break; }
                let ftid = e::msg_badge() as usize;
                if ftid != 0 { let _ = e::task_kill(ftid); }
            }
        }
        e::sleep(1);
    }
}

e::easy_entry!(main);
