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

const OP_RECONCILE: u64 = 1001;
const OP_SPAWN: u64 = 1010;
const OP_KILL: u64 = 1011;
const OP_STATUS: u64 = 1012;
const OP_DECLARE: u64 = 1013;

const UP: u64 = 0x6390;
const CFG_BAD: u64 = 0x6391;
const SPAWNED: u64 = 0x6392;
const CFG_OK: u64 = 0x6394;

const MAX_SVC: usize = 16;
const MAX_DYN: usize = 8;

static mut TIDS: [usize; MAX_SVC] = [0; MAX_SVC];
static mut NAMES: [[u8; 32]; MAX_SVC] = [[0; 32]; MAX_SVC];
static mut NLENS: [usize; MAX_SVC] = [0; MAX_SVC];
static mut NATIVE: usize = 0;
static mut STARTED: [bool; MAX_SVC] = [false; MAX_SVC];

static mut DYN_TIDS: [usize; MAX_DYN] = [0; MAX_DYN];
static mut DYN_DECLARED: [bool; MAX_DYN] = [false; MAX_DYN];

static mut FS_OPEN: u64 = 0;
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

fn find_tid(name: &[u8], n: usize) -> Option<usize> {
    let mut i = 0usize;
    while i < n {
        let l = unsafe { NLENS[i] };
        if l == name.len() && unsafe { &NAMES[i][..l] == name } { return Some(unsafe { TIDS[i] }); }
        i += 1;
    }
    None
}

/// Route named sessions inside this zone: providers get RECV, consumers SEND.
/// "zone::name" is an explicit cross-zone edge: init grants the manager a cap
/// named "name" (from the global manifest edge); we forward it to the consumer.
fn route(buf: &[u8], n: usize) {
    let mut reg_names = [[0u8; 32]; MAX_SVC];
    let mut reg_lens = [0usize; MAX_SVC];
    let mut reg_ep = [usize::MAX; MAX_SVC];
    let mut nreg = 0usize;
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        let Some(t) = find_tid(&svc.name, n) else { return };
        for k in 0..svc.provides.len() {
            let nm = match svc.provides.get(k) { Some(x) => x, None => continue };
            if nreg >= MAX_SVC || nm.len() > 32 { continue; }
            let ep = match e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
                Some(s) => s, None => continue,
            };
            let _ = e::cap_copy_named(ep, t, e::CAP_RECV | e::CAP_GRANT, nm);
            let mut name = [0u8; 32];
            name[..nm.len()].copy_from_slice(nm);
            reg_names[nreg] = name; reg_lens[nreg] = nm.len(); reg_ep[nreg] = ep; nreg += 1;
        }
    });
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        if svc.wants.is_empty() { return; }
        let Some(t) = find_tid(&svc.name, n) else { return };
        for k in 0..svc.wants.len() {
            let want = match svc.wants.get(k) { Some(x) => x, None => continue };
            let mut is_edge = false;
            let mut i = 0usize;
            while i + 1 < want.len() {
                if want[i] == b':' && want[i + 1] == b':' { is_edge = true; break; }
                i += 1;
            }
            if is_edge {
                let name = &want[i + 2..];
                if let Some(slot) = e::cap_slot_named(0, name) {
                    let _ = e::cap_copy_named(slot, t, e::CAP_SEND, name);
                } else { e::log(0xEF2F | ((k as u64 & 0xffff) << 16)); }
                continue;
            }
            let mut found = None;
            for r in 0..nreg {
                if reg_lens[r] == want.len() && &reg_names[r][..reg_lens[r]] == want { found = Some(reg_ep[r]); break; }
            }
            match found {
                Some(ep) => { let _ = e::cap_copy_named(ep, t, e::CAP_SEND, want); }
                None => { e::log(0xEF2F | ((k as u64 & 0xffff) << 16)); }
            }
        }
    });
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
                let _ = e::set_supervisor(t, unsafe { NOTIF });
                if let Some(cs) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ctl") {
                    let _ = e::cap_copy_named(cs, t, e::CAP_SEND | e::CAP_GRANT, b"zone-ctl");
                }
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
    // 3) route named sessions, then start any not-yet-started declared service
    route(buf, unsafe { NATIVE });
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
    let path: &[u8] = match path_id { 1 => b"/bin/sleepy", _ => b"/bin/echocli2" };
    let img = match load_from_fs(path) { Some(i) => i, None => { return u64::MAX; } };
    let t = match e::spawn_suspended(img) { Some(t) => t, None => { return u64::MAX; } };
    let _ = e::set_supervisor(t, unsafe { NOTIF });
    if let Some(cs) = e::cap_slot_named(e::CAP_ENDPOINT, b"zone-ctl") {
        let _ = e::cap_copy_named(cs, t, e::CAP_SEND | e::CAP_GRANT, b"zone-ctl");
    }
    // Dynamic instance: grant it the manager's "zone-ctl" cap if it wants to talk
    // back, and start it. It is NOT in the fragment; it lives until killed or the
    // manager exits (kernel subtree kill).
    let _ = e::start_task(t);
    let mut slot = None;
    for i in 0..MAX_DYN { if unsafe { DYN_TIDS[i] } == 0 { slot = Some(i); break; } }
    if let Some(i) = slot { unsafe { DYN_TIDS[i] = t; DYN_DECLARED[i] = false; } }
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
    0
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
        NOTIF = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(0);
    }
    // Read the zone-cfg region: [u64 name_len][zone name pad8][fragment]
    let rgn = match e::cap_slot_named(e::CAP_REGION, b"zone-cfg") {
        Some(s) => s, None => { e::log(CFG_BAD | (1 << 16)); e::exit(1); }
    };
    let base = match e::region_map(rgn) { Some(v) => v, None => { e::log(CFG_BAD | (2 << 16)); e::exit(1); } };
    let zlen = unsafe { core::ptr::read_unaligned(base as *const u64) } as usize;
    let zpad = (zlen + 7) & !7;
    let flen = unsafe { core::ptr::read_unaligned((base + 8 + zpad) as *const u64) } as usize;
    let frag = unsafe { e::slice_at(base + 8 + zpad + 8, flen) };
    e::log(CFG_OK | ((zlen as u64) << 16));

    // Control endpoint FIRST: use the one granted as "zone-ctl", or create our own
    // and tag it, so reconcile() forwards it to the services it spawns.
    let ctl = match e::endpoint_named(b"zone-ctl") {
        Some(x) => x,
        None => match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
            Some(slot) => {
                let _ = e::cap_copy_named(slot, e::self_tid() as usize, e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT, b"zone-ctl");
                e::cap_objid(slot).unwrap_or(0)
            }
            None => 0,
        },
    };
    let n = reconcile(frag);
    e::log(0x6395 | ((n as u64) << 16));
    if ctl != 0 {
        loop {
            let w = e::recv(ctl);
            let op = w & 0xffff_ffff;
            let arg = w >> 32;
            let r = match op {
                OP_RECONCILE => reconcile(frag) as u64,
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
                _ => u64::MAX,
            };
            let _ = e::reply(r);
        }
    }
    loop { e::sleep(1); }
}

e::easy_entry!(main);
