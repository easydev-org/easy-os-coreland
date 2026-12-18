//! zonever — verifier client that lives inside a zone and exercises its manager's
//! dynamic control endpoint ("zone-ctl", forwarded by the manager to its children).
//!
//! Sequence:
//!   1. call OP_STATUS        -> n0 (declared services alive)
//!   2. call OP_SPAWN(1)      -> tid of a dynamically spawned echosrv2
//!   3. call OP_STATUS        -> n1 (n0 + 1)
//!   4. call OP_KILL(tid)     -> 1
//!   5. call OP_STATUS        -> n2 (== n0)
//! Success marker: 0x63B0 ZONE_DYN_OK (all five checks true).
#![no_std]
#![no_main]
use easyrt as e;

const OP_SPAWN: u64 = 1010;
const OP_KILL: u64 = 1011;
const OP_STATUS: u64 = 1012;
const OP_SUBZONE: u64 = 1014;
const OP_SET_QUOTA: u64 = 1015;
const OP_QUOTA: u64 = 1016;
const OP_UPDATE_FRAG: u64 = 1017;
const OP_ROLLBACK_FRAG: u64 = 1018;
const OP_GEN: u64 = 1019;
const OP_SET_MEM_QUOTA: u64 = 1020;
const OP_MEM_QUOTA: u64 = 1021;
const OP_ALLOC_PAGES: u64 = 1022;
const OP_FREE_PAGES: u64 = 1023;
const OP_MEM_USED: u64 = 1024;
const OP_SET_SC_QUOTA: u64 = 1025;
const OP_SC_QUOTA: u64 = 1026;
const OP_SC_USED: u64 = 1027;
const OP_ALLOC_SC: u64 = 1028;
const OP_FREE_SC: u64 = 1029;
const OP_SET_NET_QUOTA: u64 = 1030;
const OP_NET_QUOTA: u64 = 1031;
const NS_REGISTER: u64 = 0x7301;
const NS_RESOLVE: u64 = 0x7302;
const NS_OK: u64 = 1;
const NS_ERR: u64 = 0;

fn put_u64(buf: &mut [u8], off: usize, v: u64) -> usize {
    let b = v.to_le_bytes();
    let mut i = 0; while i < 8 { buf[off + i] = b[i]; i += 1; }
    off + 8
}
fn put_iface(buf: &mut [u8], off: usize, name: &[u8], arg: u32) -> usize {
    let mut o = put_u64(buf, off, name.len() as u64);
    o = put_bytes(buf, o, name);
    put_u64(buf, o, arg as u64)
}
fn put_bytes(buf: &mut [u8], off: usize, s: &[u8]) -> usize {
    let pad = (s.len() + 7) & !7;
    let mut i = 0; while i < s.len() { buf[off + i] = s[i]; i += 1; }
    off + pad
}

/// Build a v3 zone fragment: zonever (keeps itself, declares subzone-admin) +
/// `nsleepy` sleepy services. Used for the hot fragment-update/rollback checks.
fn build_updated_fragment(buf: &mut [u8], nsleepy: usize) -> usize {
    let mut o = 0usize;
    o = put_u64(buf, o, 0x4541_5359_4d46_5354); // MAGIC
    o = put_u64(buf, o, 3); // version
    o = put_u64(buf, o, (1 + nsleepy) as u64); // services
    // service 1: ver (zonever), ifaces=[subzone-admin], wants echo2
    o = put_u64(buf, o, 3); o = put_bytes(buf, o, b"ver");
    o = put_u64(buf, o, 0); // zone
    let p = b"/bin/zonever";
    o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
    o = put_u64(buf, o, 0); // need
    o = put_u64(buf, o, 0); // persist
    o = put_u64(buf, o, 3); // n_ifaces
    let inf = b"subzone-admin";
    o = put_u64(buf, o, inf.len() as u64); o = put_bytes(buf, o, inf);
    o = put_u64(buf, o, 0); // iface arg
    let inf2 = b"fs-open-send";
    o = put_u64(buf, o, inf2.len() as u64); o = put_bytes(buf, o, inf2);
    o = put_u64(buf, o, 0); // iface arg
    o = put_iface(buf, o, b"net-session", 9999); // allowed TCP port
    o = put_u64(buf, o, 0); // provides
    o = put_u64(buf, o, 1); // wants count
    o = put_u64(buf, o, 5); o = put_bytes(buf, o, b"echo2");
    o = put_u64(buf, o, u64::MAX); // PATH_MARKER
    // service 2/3: sleepy1, sleepy2 -> /bin/sleepy, persistent
    let names: [&[u8]; 2] = [b"sleepy1", b"sleepy2"];
    for nm in &names[..nsleepy] {
        let nm: &[u8] = nm;
        o = put_u64(buf, o, nm.len() as u64); o = put_bytes(buf, o, nm);
        o = put_u64(buf, o, 0); // zone
        let p = b"/bin/sleepy";
        o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
        o = put_u64(buf, o, 0); // need
        o = put_u64(buf, o, 1); // persist
        o = put_u64(buf, o, 0); // n_ifaces
        o = put_u64(buf, o, 0); // provides
        o = put_u64(buf, o, 0); // wants
        o = put_u64(buf, o, u64::MAX); // PATH_MARKER
    }
    // v3 zones section: 0 zones
    o = put_u64(buf, o, 0);
    o
}

fn call(ctl: u64, rep: u64, op: u64, arg: u64) -> u64 {
    e::call(ctl, rep, op | (arg << 32))
}

fn main() -> ! {
    e::log(0x63A0); // ZONEVER_UP
    let ctl = match e::endpoint_named(b"zone-ctl") {
        Some(x) => x, None => { e::log(0x63A1); e::exit(1) }
    };
    let rep_slot = match e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x63A2); e::exit(1) }
    };
    let rep = match e::cap_objid(rep_slot) { Some(x) => x, None => { e::log(0x63A3); e::exit(1) } };

    // Give the declared services a moment to come up before counting.
    e::sleep(100);
    let n0 = call(ctl, rep, OP_STATUS, 0);
    e::log(0x63A4 | ((n0 & 0xffff) << 16));
    let tid = call(ctl, rep, OP_SPAWN, 1);
    e::log(0x63A5 | ((tid & 0xffff) << 16));
    if tid == u64::MAX { e::exit(1); }
    e::sleep(50);
    let n1 = call(ctl, rep, OP_STATUS, 0);
    let k = call(ctl, rep, OP_KILL, tid);
    e::sleep(50);
    let n2 = call(ctl, rep, OP_STATUS, 0);
    e::log(0x63A6 | ((n1 & 0xffff) << 16));
    e::log(0x63A7 | ((k & 0xffff) << 16));
    e::log(0x63A8 | ((n2 & 0xffff) << 16));
    // Privilege check: OP_SUBZONE on the plain zone-ctl endpoint must be DENIED.
    let denied = call(ctl, rep, OP_SUBZONE, 0);
    let denied_ok = denied == u64::MAX;
    e::log(0x63B2 | ((denied_ok as u64) << 16));
    // Per-zone quota: set max dynamic services = 1, verify a 2nd dynamic spawn is
    // refused (u64::MAX), then lift the quota and verify spawn works again.
    let adm_ep = e::endpoint_named(b"zone-admin-ctl");
    let quota_ok = match adm_ep {
        Some(a) => {
            let _ = call(a, rep, OP_SET_QUOTA, 1);
            let q = call(a, rep, OP_QUOTA, 0);
            let d1 = call(ctl, rep, OP_SPAWN, 1); // 1st dynamic: allowed (quota=1)
            let d2 = call(ctl, rep, OP_SPAWN, 1); // 2nd dynamic: refused (quota hit)
            if d1 != u64::MAX { let _ = call(ctl, rep, OP_KILL, d1); }
            let _ = call(a, rep, OP_SET_QUOTA, 0); // lift quota
            let d3 = call(ctl, rep, OP_SPAWN, 1); // allowed again
            if d3 != u64::MAX { let _ = call(ctl, rep, OP_KILL, d3); }
            q == 1 && d1 != u64::MAX && d2 == u64::MAX && d3 != u64::MAX
        }
        None => false,
    };
    e::log(0x63B3 | ((quota_ok as u64) << 16));
    // Subzone: ask our manager (via the admin endpoint, granted only because this
    // service declares subzone-admin in the zone fragment) to spawn a child
    // zone-manager (its own fragment region + fs-open).
    let sub = match adm_ep {
        Some(a) => call(a, rep, OP_SUBZONE, 0),
        None => u64::MAX,
    };
    e::log(0x63B1 | ((sub & 0xffff) << 16));
    // Subzone isolation: the subzone manager inherits the same authority and
    // spawns /bin/subver inside /z/sub, which verifies the same per-zone fs/net
    // contract (marker 0x63F0, asserted by the regression script). Wait for it
    // to run before this verifier exits and the test tears the zone down.
    e::sleep(300);
    // Hot fragment update + multi-generation rollback:
    //   gen1 = boot fragment (n0 alive)
    //   update -> gen2 (ver + sleepy1 + sleepy2): n0+1
    //   update -> gen3 (ver + sleepy1):          n0
    //   rollback -> gen2:                        n0+1
    //   rollback -> gen1:                        n0
    //   update -> gen2 again:                    n0+1 (final state)
    let mut upd_ok = false;
    if let Some(a) = adm_ep {
        let send_frag = |nsleepy: usize| -> bool {
            match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                Some(pg) => match e::map_shared(pg) {
                    Some(va) => {
                        let dst = unsafe { e::slice_at_mut(va, 4096) };
                        let hdr = put_u64(dst, 0, 0);
                        let flen = build_updated_fragment(&mut dst[hdr..], nsleepy);
                        let _ = put_u64(dst, 0, flen as u64);
                        e::send_cap(a, OP_UPDATE_FRAG, pg);
                        true
                    }
                    None => false,
                },
                None => false,
            }
        };
        let _ = send_frag(2); // gen2
        e::sleep(150);
        let n3 = call(ctl, rep, OP_STATUS, 0);
        let g3 = call(a, rep, OP_GEN, 0);
        e::log(0x63B4 | ((n3 & 0xffff) << 16));
        let _ = send_frag(1); // gen3
        e::sleep(150);
        let n4 = call(ctl, rep, OP_STATUS, 0);
        let g4 = call(a, rep, OP_GEN, 0);
        e::log(0x63B6 | ((n4 & 0xffff) << 16));
        let _ = call(a, rep, OP_ROLLBACK_FRAG, 0); // -> gen2
        e::sleep(150);
        let n5 = call(ctl, rep, OP_STATUS, 0);
        let _ = call(a, rep, OP_ROLLBACK_FRAG, 0); // -> gen1
        e::sleep(150);
        let n6 = call(ctl, rep, OP_STATUS, 0);
        let g6 = call(a, rep, OP_GEN, 0);
        // A third rollback must fail (no older generation).
        let r3 = call(a, rep, OP_ROLLBACK_FRAG, 0);
        e::log(0x63B7 | ((n5 & 0xffff) << 16) | (((n6 & 0xffff) as u64) << 32));
        let _ = send_frag(2); // back to gen2 (n0+1) for the final state
        e::sleep(150);
        let n7 = call(ctl, rep, OP_STATUS, 0);
        upd_ok = n3 == n0 + 1 && g3 == 2 && n4 == n0 && g4 == 3
            && n5 == n0 + 1 && n6 == n0 && g6 == 1 && r3 == u64::MAX && n7 == n0 + 1;
    }
    e::log(0x63B5 | ((upd_ok as u64) << 16));
    // Per-zone memory quota: set 16 pages; alloc 8 -> ok, alloc 8 -> ok,
    // alloc 1 -> refused (quota), used == 16, free 4, alloc 4 -> ok.
    let mem_ok = match adm_ep {
        Some(a) => {
            let _ = call(a, rep, OP_SET_MEM_QUOTA, 16);
            let q = call(a, rep, OP_MEM_QUOTA, 0);
            let a1 = call(a, rep, OP_ALLOC_PAGES, 8);
            let a2 = call(a, rep, OP_ALLOC_PAGES, 8);
            let a3 = call(a, rep, OP_ALLOC_PAGES, 1); // refused
            let used1 = call(a, rep, OP_MEM_USED, 0);
            let _ = call(a, rep, OP_FREE_PAGES, 4);
            let a4 = call(a, rep, OP_ALLOC_PAGES, 4);
            let used2 = call(a, rep, OP_MEM_USED, 0);
            let _ = call(a, rep, OP_SET_MEM_QUOTA, 0);
            let _ = call(a, rep, OP_FREE_PAGES, 16);
            q == 16 && a1 == 1 && a2 == 1 && a3 == u64::MAX && used1 == 16 && a4 == 1 && used2 == 16
        }
        None => false,
    };
    e::log(0x63B8 | ((mem_ok as u64) << 16));
    // Per-zone resource isolation: the zone fragment declared blk-data-rw (the
    // zone manager holds it -> forwarded) and net-device (the zone manager does
    // NOT hold it -> denied, 0x63DA). A service cannot obtain a device cap the
    // zone was not granted.
    let res_blk = e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data").is_some()
        || e::cap_slot_named(e::CAP_REGION, b"blk-data").is_some();
    let res_net = e::cap_slot_named(e::CAP_DEVICE, b"net-device").is_some();
    // blk-data present is reported in the marker high bits; net-device must be
    // absent (a zone that was not granted net cannot get it from its manager).
    let res_ok = !res_net;
    e::log(0x63BA | ((res_blk as u64) << 16));
    // Zone-scoped nameserver: register a name with our own endpoint cap, resolve
    // it back (must get a cap), and resolve an unknown name (must fail). This
    // exercises the per-zone registry only services of THIS zone can reach.
    let ns_ok = match e::endpoint_named(b"zone-ns") {
        Some(ns) => {
            let my_ep = e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT);
            let rep2 = e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT);
            match (my_ep, rep2) {
                (Some(mine), Some(rep_s)) => {
                    let mine_id = e::cap_objid(mine).unwrap_or(0);
                    let rep2_id = e::cap_objid(rep_s).unwrap_or(0);
                    let nm: u64 = 0x6d796563; // "myec"
                    // Register: the transferred cap is our endpoint; the manager
                    // replies on it with NS_OK.
                    e::send_cap(ns, NS_REGISTER | (nm << 16), mine);
                    let reg_r = e::recv(mine_id);
                    // Resolve: pass our reply endpoint as the transferred cap.
                    e::send_cap(ns, NS_RESOLVE | (nm << 16), rep_s);
                    let got = e::recv(rep2_id);
                    let got_cap = e::last_cap_slot();
                    let ok1 = reg_r == NS_OK && got == NS_OK && got_cap >= 0;
                    // Unknown name must be refused.
                    let rep3 = e::create_endpoint(e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT);
                    let ok2 = match rep3 {
                        Some(r3) => {
                            let r3_id = e::cap_objid(r3).unwrap_or(0);
                            e::send_cap(ns, NS_RESOLVE | ((0xdead_beefu64) << 16), r3);
                            e::recv(r3_id) == NS_ERR
                        }
                        None => false,
                    };
                    ok1 && ok2
                }
                _ => false,
            }
        }
        None => false,
    };
    e::log(0x63B9 | ((ns_ok as u64) << 16));
    // Per-zone SC quota: set 100 ticks/period; alloc 60 -> ok, alloc 60 -> refused,
    // used == 60, free 60, alloc 100 -> ok, lift quota.
    let sc_ok = match adm_ep {
        Some(a) => {
            let _ = call(a, rep, OP_SET_SC_QUOTA, 100);
            let q = call(a, rep, OP_SC_QUOTA, 0);
            let s1 = call(a, rep, OP_ALLOC_SC, 60);
            let s2 = call(a, rep, OP_ALLOC_SC, 60); // refused
            let used = call(a, rep, OP_SC_USED, 0);
            let _ = call(a, rep, OP_FREE_SC, 60);
            let s3 = call(a, rep, OP_ALLOC_SC, 100);
            let _ = call(a, rep, OP_FREE_SC, 100);
            let _ = call(a, rep, OP_SET_SC_QUOTA, 0);
            q == 100 && s1 == 1 && s2 == u64::MAX && used == 60 && s3 == 1
        }
        None => false,
    };
    e::log(0x63BB | ((sc_ok as u64) << 16));
    // Zone argv/env startup channel: this service was spawned by the zone manager
    // with a startup page; argv[0] must be "zone-svc" and env ZONE=1.
    let mut ab = [0u8; 32];
    let an = e::startup_argv(0, &mut ab);
    let mut eb = [0u8; 32];
    let en = e::startup_env(0, &mut eb);
    let argv_ok = an == 8 && &ab[..8] == b"zone-svc" && en == 6 && &eb[..6] == b"ZONE=1";
    e::log(0x63BC | ((argv_ok as u64) << 16));
    // Per-zone fs view (seL4/Genode session-root model): this service holds a
    // BADGED fs-open-send cap (badge = name_hash("/z/<zone>")); opening a session
    // rooted there confines all paths to that subtree. Reading "." inside works;
    // a path into another zone, ".." traversal, and setting a different root are
    // all refused.
    let mut fsv = [0u8; 64];
    let mut fl = 0usize;
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 64];
        let n = e::startup_env(i, &mut tmp);
        let e_ = &tmp[..n];
        if e_.starts_with(b"ZONE_FS_ROOT=") {
            let p = &e_[13..];
            let m = core::cmp::min(p.len(), 64);
            fsv[..m].copy_from_slice(&p[..m]);
            fl = m;
            break;
        }
    }
    let root_path: [u8; 64] = fsv;
    let mut inside_ok = false;
    let mut escape_ok = false;
    let mut setroot_ok = false;

    let fs_ok = if fl > 0 {
        match e::endpoint_named(b"fs-open-send") {
            Some(fe) => {
                // 1) open rooted session, read inside file (created by the test
                //    image at <root>/inside.txt)
                let r1 = e::FsSession::open_root(fe, &root_path[..fl]);
                inside_ok = match r1 {
                    Some(sess) => match sess.try_read_all(b"/inside.txt") {
                        Ok((b, n)) => n == 1 && b.as_slice()[0] == b'A',
                        Err(_) => false,
                    },
                    None => false,
                };
                // 2) escape attempts via a fresh ROOTED session must fail:
                //    parent traversal, absolute other-zone path, global root file.
                let r2 = e::FsSession::open_root(fe, &root_path[..fl]);
                escape_ok = match r2 {
                    Some(sess) => {
                        let a = sess.try_read_all(b"/../b/inside.txt").is_err();
                        let b = sess.try_read_all(b"/z/b/inside.txt").is_err();
                        let c = sess.try_read_all(b"/top.txt").is_err();
                        a && b && c
                    }
                    None => false,
                };
                // 3) a session with a DIFFERENT root must be refused at SOP_SET_ROOT
                //    (badge mismatch: the kernel-stamped badge on the cap ties it
                //    to exactly one root path; another path's hash differs).
                let r3 = e::FsSession::open_root(fe, b"/z/b");
                setroot_ok = r3.is_none();
                inside_ok && escape_ok && setroot_ok
            }
            None => false,
        }
    } else { false };
    e::log(0x63BD | ((fs_ok as u64) << 16));
    // Per-zone network connection quota: set quota=1, connect one session to the
    // allowed port -> ok; a second concurrent connect must be refused by the
    // netstack per-zone quota (0x7505); lift quota and connect again -> ok.
    let net_quota_ok = match adm_ep {
        Some(a) => {
            let _ = call(a, rep, OP_SET_NET_QUOTA, 1);
            let q = call(a, rep, OP_NET_QUOTA, 0);
            let ok2 = match e::endpoint_named(b"net-open-send") {
                Some(open_ep) => {
                    let s1 = e::TcpSession::open(open_ep);
                    let s2 = e::TcpSession::open(open_ep);
                    let c1 = match &s1 { Some(t) => t.connect([10, 0, 2, 2], 9999), None => false };
                    let c2 = match &s2 { Some(t) => t.connect([10, 0, 2, 2], 9999), None => false };
                    if let Some(t) = &s1 { t.close(); }
                    if let Some(t) = &s2 { t.close(); }
                    // lift quota; a fresh connect must succeed again
                    let _ = call(a, rep, OP_SET_NET_QUOTA, 0);
                    let s3 = e::TcpSession::open(open_ep);
                    let c3 = match &s3 { Some(t) => t.connect([10, 0, 2, 2], 9999), None => false };
                    if let Some(t) = &s3 { t.close(); }
                    c1 && !c2 && c3
                }
                None => false,
            };
            q == 1 && ok2
        }
        None => false,
    };
    e::log(0x63D6 | ((net_quota_ok as u64) << 16));
    // Per-zone network isolation: the zone fragment declares net-session with
    // arg=9999 (allowed TCP port). The manager registered (zone label, 9999)
    // with netstack's ACL and forwarded its net-open-send cap BADGED with the
    // zone label. The service holds NO raw net-device.
    let raw_net_dev = e::cap_slot_named(e::CAP_DEVICE, b"net-device").is_some();
    let net_ok = if let Some(open_ep) = e::endpoint_named(b"net-open-send") {
        if let Some(ts) = e::TcpSession::open(open_ep) {
            let allow_conn = ts.connect([10, 0, 2, 2], 9999);
            let deny_conn  = !ts.connect([10, 0, 2, 2], 9998);
            let allow_list = ts.listen(9999);
            let deny_list  = !ts.listen(1);
            ts.close();
            allow_conn && deny_conn && allow_list && deny_list
        } else { false }
    } else { false };
    e::log(0x63D5 | ((net_ok as u64) << 16) | ((if raw_net_dev {1u64} else {0}) << 24));
    let net_iso_ok = net_ok && !raw_net_dev;
    // The subzone manager starts its own service asynchronously; wait until it
    // logs its CFG_OK marker (0x6394) so the test observes a live subzone.
    let mut wt = 0u64;
    while !e::task_alive(sub as usize) && wt < 50 { e::sleep(10); wt += 1; }
    e::sleep(100);
    if n1 == n0 + 1 && k == 1 && n2 == n0 && denied_ok && quota_ok && mem_ok && ns_ok && res_ok && sc_ok && argv_ok && fs_ok && net_iso_ok && net_quota_ok && sub != u64::MAX && upd_ok {
        e::log(0x63B0); // ZONE_DYN_OK
        e::exit(0)
    } else {
        e::log(0x63BF);
        e::exit(1)
    }
}

e::easy_entry!(main);
