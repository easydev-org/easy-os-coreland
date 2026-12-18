//! switchctl_rs — the declarative `switch` CLI (NixOS `nixos-rebuild switch`).
//!
//! A real argv-driven front-end over init's control protocol (`init-ctl`, opcodes
//! RECONCILE=1001, SWITCH=1002, ROLLBACK=1003):
//!
//!   switchctl diff [PATH] [--root DIR] [--set SPEC]...   print a config diff
//!   switchctl switch [PATH] [--root DIR] [--set SPEC]... validate + stage + SWITCH
//!   switchctl rollback                                    restore generation 1
//!   switchctl reconcile                                   re-read live manifest
//!   switchctl                                             legacy demo: SWITCH+ROLLBACK
//!
//! PATH is a manifest (v3) read from the fs session granted under `fs-open-send`
//! (rooted at `--root` / `ZONE_FS_ROOT`); without PATH the target is the control
//! page's manifest (`manifest-ctl`). The live/current manifest for diffing is the
//! `live-manifest` region init owns and loads at boot. `--set` applies a small
//! declarative edit to the target before diffing/switching:
//!   --set add=<name>:<path>[/persist]      add a service (root zone)
//!   --set drop=<name>                      drop a service
//!   --set zone=<name>:<cfg>:<mgr>          add/update a zone entry
//!
//! The diff is human-readable on the serial console (`switchctl: ...`) and logged
//! as a compact tag: DIFF_DONE | added<<16 | removed<<24 | changed<<32 | same<<40.
//! On `switch`, the target manifest is copied into the control page and SWITCH is
//! sent; init validates and reconciles the new generation (services removed are
//! killed, added ones spawned, unchanged ones untouched).

#![no_std]
#![no_main]
#![deny(unsafe_code)]

use easyrt as e;

const RECONCILE: u64 = 1001;
const SWITCH: u64 = 1002;
const ROLLBACK: u64 = 1003;

const UP: u64 = 0xC501;
const DONE: u64 = 0xC5D0;
const NO_ARGV_FALLBACK: u64 = 0xC5F0;
const BAD_ARGS: u64 = 0xC5B0;
const NO_CTL: u64 = 0xC5B1;
const NO_PAGE: u64 = 0xC5B2;
const NO_FS: u64 = 0xC5B3;
const NO_CFG: u64 = 0xC5B4;
const BAD_CFG: u64 = 0xC5B5;
const STAGE_TOO_BIG: u64 = 0xC5B6;
const EDITED: u64 = 0xC5B7;
const NO_LIVE: u64 = 0xC5B8;
const DIFF_DONE: u64 = 0xC5C0;
const SWITCH_SENT: u64 = 0xC5D1;
const ROLLBACK_SENT: u64 = 0xC5D2;
const RECONCILE_SENT: u64 = 0xC5D3;

const PAGE_MAX: usize = 4096;
const MAX_SVC: usize = 16;

fn puts(s: &[u8]) { e::console_write(s); }

fn put_u64(mut v: u64) {
    let mut d = [0u8; 20];
    let mut i = 20usize;
    if v == 0 { i -= 1; d[i] = b'0'; }
    while v > 0 { i -= 1; d[i] = b'0' + (v % 10) as u8; v /= 10; }
    puts(&d[i..]);
}

fn read_env(key: &[u8], out: &mut [u8]) -> usize {
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 128];
        let n = e::startup_env(i, &mut tmp);
        let v = &tmp[..n];
        if v.len() > key.len() && &v[..key.len()] == key && v[key.len()] == b'=' {
            let p = &v[key.len() + 1..];
            let m = core::cmp::min(p.len(), out.len());
            out[..m].copy_from_slice(&p[..m]);
            return m;
        }
    }
    0
}

fn eq(a: &[u8], b: &[u8]) -> bool { a == b }

/// Walk a manifest buffer (v1..v3, including the v3 zones section) to find its
/// exact byte length; returns 0 if the buffer does not look like a manifest.
fn scan_manifest_len(buf: &[u8]) -> usize {
    if buf.len() < 24 { return 0; }
    let rd = |off: usize| -> Option<u64> {
        if off + 8 > buf.len() { return None; }
        let mut a = [0u8; 8]; a.copy_from_slice(&buf[off..off + 8]);
        Some(u64::from_le_bytes(a))
    };
    match rd(0) { Some(v) if v == manifest::MAGIC => {}, _ => return 0 }
    let ver = match rd(8) { Some(v) => v, None => return 0 };
    if ver < 1 || ver > manifest::VERSION { return 0; }
    let cnt = match rd(16) { Some(v) => v as usize, None => return 0 };
    if cnt > manifest::MAX_SERVICES { return 0; }
    let mut off = 24usize;
    for _ in 0..cnt {
        let nl = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
        if nl > manifest::MAX_NAME || off + ((nl + 7) & !7) > buf.len() { return 0; }
        off += (nl + 7) & !7;
        if ver >= 2 {
            let zl = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
            if zl > manifest::MAX_ZONE || off + ((zl + 7) & !7) > buf.len() { return 0; }
            off += (zl + 7) & !7;
        }
        let pl = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
        if pl > manifest::MAX_NAME || off + ((pl + 7) & !7) > buf.len() { return 0; }
        off += (pl + 7) & !7;
        off += 16; // need + flags
        let nif = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
        if nif > manifest::MAX_IFACES { return 0; }
        for _ in 0..nif {
            let il = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
            if il > manifest::MAX_NAME || off + ((il + 7) & !7) + 8 > buf.len() { return 0; }
            off += ((il + 7) & !7) + 8;
        }
        for _ in 0..2 {
            let k = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
            if k > manifest::MAX_IFACES { return 0; }
            for _ in 0..k {
                let l = match rd(off) { Some(v) => v as usize, None => return 0 }; off += 8;
                if l > manifest::MAX_NAME || off + ((l + 7) & !7) > buf.len() { return 0; }
                off += (l + 7) & !7;
            }
        }
        let el = match rd(off) { Some(v) => v, None => return 0 }; off += 8;
        if el != manifest::PATH_MARKER {
            let l = el as usize;
            if l > buf.len() || off + ((l + 7) & !7) > buf.len() { return 0; }
            off += (l + 7) & !7;
        }
    }
    if ver >= 3 {
        if let Some(nz) = rd(off) {
            let nz = nz as usize;
            if nz > manifest::MAX_SERVICES { return 0; }
            let mut o2 = off + 8;
            for _ in 0..nz {
                for &max in &[manifest::MAX_ZONE, manifest::MAX_NAME, manifest::MAX_NAME] {
                    let l = match rd(o2) { Some(v) => v as usize, None => return 0 }; o2 += 8;
                    if l > max || o2 + ((l + 7) & !7) > buf.len() { return 0; }
                    o2 += (l + 7) & !7;
                }
            }
            return o2;
        }
    }
    off
}

/// Compact service identity for diffing.
#[derive(Clone, Copy)]
struct SvcKey {
    name: [u8; 32], nlen: usize,
    zone: [u8; 32], zlen: usize,
    path: [u8; 48], plen: usize,
    persist: bool, nif: u32, nprov: u32, nwant: u32,
    need: u32,
}
const EMPTY_KEY: SvcKey = SvcKey {
    name: [0; 32], nlen: 0, zone: [0; 32], zlen: 0, path: [0; 48], plen: 0,
    persist: false, nif: 0, nprov: 0, nwant: 0, need: 0,
};

fn same_key(a: &SvcKey, b: &SvcKey) -> bool {
    a.nlen == b.nlen && a.name[..a.nlen] == b.name[..b.nlen]
        && a.zlen == b.zlen && a.zone[..a.zlen] == b.zone[..b.zlen]
        && a.plen == b.plen && a.path[..a.plen] == b.path[..b.plen]
        && a.persist == b.persist && a.nif == b.nif && a.nprov == b.nprov
        && a.nwant == b.nwant && a.need == b.need
}

fn keys_of(buf: &[u8], out: &mut [SvcKey; MAX_SVC]) -> Result<usize, ()> {
    let mut n = 0usize;
    let r = manifest::parse(buf, |svc| {
        if n >= out.len() { return; }
        let mut k = EMPTY_KEY;
        let nl = core::cmp::min(svc.name.len(), 32);
        k.name[..nl].copy_from_slice(&svc.name[..nl]); k.nlen = nl;
        let zl = core::cmp::min(svc.zone.len(), 32);
        k.zone[..zl].copy_from_slice(&svc.zone[..zl]); k.zlen = zl;
        let p = if svc.is_path { svc.path } else { b"<inline>" };
        let pl = core::cmp::min(p.len(), 48);
        k.path[..pl].copy_from_slice(&p[..pl]); k.plen = pl;
        k.persist = svc.persist;
        k.nif = svc.ifaces.len() as u32;
        k.nprov = svc.provides.len() as u32;
        k.nwant = svc.wants.len() as u32;
        k.need = svc.need.0;
        out[n] = k; n += 1;
    });
    match r { Ok(_) => Ok(n), Err(_) => Err(()) }
}

/// Print + count diff between `cur` and `want`. Returns (added, removed, changed, same).
fn diff_services(cur: &[SvcKey; MAX_SVC], ncur: usize, want: &[SvcKey; MAX_SVC], nwant: usize) -> (u64, u64, u64, u64) {
    let mut added = 0u64; let mut removed = 0u64; let mut changed = 0u64; let mut same = 0u64;
    for w in 0..nwant {
        let mut found = false;
        for c in 0..ncur {
            if cur[c].nlen == want[w].nlen && cur[c].name[..cur[c].nlen] == want[w].name[..want[w].nlen]
                && cur[c].zlen == want[w].zlen && cur[c].zone[..cur[c].zlen] == want[w].zone[..want[w].zlen]
            {
                found = true;
                if same_key(&cur[c], &want[w]) { same += 1; }
                else {
                    changed += 1;
                    puts(b"switchctl: ~ "); puts(&want[w].name[..want[w].nlen]); puts(b"\n");
                }
                break;
            }
        }
        if !found {
            added += 1;
            puts(b"switchctl: + "); puts(&want[w].name[..want[w].nlen]);
            if want[w].plen > 0 && &want[w].path[..want[w].plen] != b"<inline>" {
                puts(b" ("); puts(&want[w].path[..want[w].plen]); puts(b")");
            }
            puts(b"\n");
        }
    }
    for c in 0..ncur {
        let mut found = false;
        for w in 0..nwant {
            if cur[c].nlen == want[w].nlen && cur[c].name[..cur[c].nlen] == want[w].name[..want[w].nlen]
                && cur[c].zlen == want[w].zlen && cur[c].zone[..cur[c].zlen] == want[w].zone[..want[w].zlen]
            { found = true; break; }
        }
        if !found {
            removed += 1;
            puts(b"switchctl: - "); puts(&cur[c].name[..cur[c].nlen]); puts(b"\n");
        }
    }
    (added, removed, changed, same)
}

/// Print + count diff of the v3 zones sections. Returns (added, removed, same).
fn diff_zones(cur: &[u8], want: &[u8]) -> (u64, u64, u64) {
    let mut added = 0u64; let mut removed = 0u64; let mut same = 0u64;
    let _ = manifest::parse_zones(want, |z: manifest::Zone| {
        let mut found = false;
        let _ = manifest::parse_zones(cur, |cz: manifest::Zone| {
            if cz.name == z.name && cz.cfg_path == z.cfg_path && cz.manager == z.manager { found = true; }
        });
        if found { same += 1; }
        else { added += 1; puts(b"switchctl: + zone "); puts(z.name); puts(b"\n"); }
    });
    let _ = manifest::parse_zones(cur, |cz: manifest::Zone| {
        let mut found = false;
        let _ = manifest::parse_zones(want, |z: manifest::Zone| {
            if z.name == cz.name && z.cfg_path == cz.cfg_path && z.manager == cz.manager { found = true; }
        });
        if !found { removed += 1; puts(b"switchctl: - zone "); puts(cz.name); puts(b"\n"); }
    });
    (added, removed, same)
}

/// Apply declarative `--set` edits to `target[..tlen]`, producing the new
/// manifest in `out` (returns new length, 0 on failure).
fn apply_edits(target: &[u8], tlen: usize, edits: &[&[u8]], out: &mut [u8]) -> usize {
    let src = &target[..tlen];
    // Parse edits into fixed tables.
    let mut drops: [[u8; 32]; 8] = [[0; 32]; 8]; let mut ndrop = 0usize; let mut dropl = [0usize; 8];
    let mut adds: [[u8; 96]; 8] = [[0; 96]; 8]; let mut nadd = 0usize; let mut addl = [0usize; 8];
    let mut zed: [[u8; 96]; 8] = [[0; 96]; 8]; let mut nzed = 0usize; let mut zedl = [0usize; 8];
    for &ed in edits {
        if ed.starts_with(b"drop=") && ndrop < 8 {
            let b = &ed[5..]; let l = core::cmp::min(b.len(), 32);
            drops[ndrop][..l].copy_from_slice(&b[..l]); dropl[ndrop] = l; ndrop += 1;
        } else if ed.starts_with(b"add=") && nadd < 8 {
            let b = &ed[4..]; let l = core::cmp::min(b.len(), 96);
            adds[nadd][..l].copy_from_slice(&b[..l]); addl[nadd] = l; nadd += 1;
        } else if ed.starts_with(b"zone=") && nzed < 8 {
            let b = &ed[5..]; let l = core::cmp::min(b.len(), 96);
            zed[nzed][..l].copy_from_slice(&b[..l]); zedl[nzed] = l; nzed += 1;
        } else {
            return 0;
        }
    }
    // Collect zones into owned buffers first.
    let mut zn: [[u8; 32]; MAX_SVC] = [[0; 32]; MAX_SVC]; let mut znl = [0usize; MAX_SVC];
    let mut zc: [[u8; 40]; MAX_SVC] = [[0; 40]; MAX_SVC]; let mut zcl = [0usize; MAX_SVC];
    let mut zm: [[u8; 32]; MAX_SVC] = [[0; 32]; MAX_SVC]; let mut zml = [0usize; MAX_SVC];
    let mut nz = 0usize;
    let _ = manifest::parse_zones(src, |z: manifest::Zone| {
        if nz >= MAX_SVC { return; }
        let l = core::cmp::min(z.name.len(), 32); zn[nz][..l].copy_from_slice(&z.name[..l]); znl[nz] = l;
        let c = core::cmp::min(z.cfg_path.len(), 40); zc[nz][..c].copy_from_slice(&z.cfg_path[..c]); zcl[nz] = c;
        let m = core::cmp::min(z.manager.len(), 32); zm[nz][..m].copy_from_slice(&z.manager[..m]); zml[nz] = m;
        nz += 1;
    });
    // Apply zone edits before building the zones section.
    for z in 0..nzed {
        let spec = &zed[z][..zedl[z]];
        let mut parts: [&[u8]; 3] = [b""; 3]; let mut pi = 0usize; let mut start = 0usize;
        for i in 0..=spec.len() {
            if i == spec.len() || spec[i] == b':' {
                if pi < 3 { parts[pi] = &spec[start..i]; pi += 1; }
                start = i + 1;
            }
        }
        if pi < 3 || parts[0].is_empty() || parts[1].is_empty() || parts[2].is_empty() { return 0; }
        let mut replaced = false;
        for k in 0..nz {
            if znl[k] == parts[0].len() && &zn[k][..znl[k]] == parts[0] {
                let c = core::cmp::min(parts[1].len(), 40); zc[k][..c].copy_from_slice(&parts[1][..c]); zcl[k] = c;
                let m = core::cmp::min(parts[2].len(), 32); zm[k][..m].copy_from_slice(&parts[2][..m]); zml[k] = m;
                replaced = true;
            }
        }
        if !replaced {
            if nz >= MAX_SVC { return 0; }
            let l = core::cmp::min(parts[0].len(), 32); zn[nz][..l].copy_from_slice(&parts[0][..l]); znl[nz] = l;
            let c = core::cmp::min(parts[1].len(), 40); zc[nz][..c].copy_from_slice(&parts[1][..c]); zcl[nz] = c;
            let m = core::cmp::min(parts[2].len(), 32); zm[nz][..m].copy_from_slice(&parts[2][..m]); zml[nz] = m;
            nz += 1;
        }
    }
    // Count the final services first: manifest::Builder takes the total service
    // count in the header up front (it does not patch it afterwards).
    let mut kept = 0usize;
    let _ = manifest::parse(src, |svc: manifest::Service| {
        let mut dropped = false;
        for d in 0..ndrop {
            if svc.name.len() == dropl[d] && svc.name == &drops[d][..dropl[d]] { dropped = true; }
        }
        if !dropped { kept += 1; }
    });
    let total = kept + nadd;
    if total > manifest::MAX_SERVICES { return 0; }
    // Rebuild services (parse callback lifetime is per-call; build inline).
    let mut b = match manifest::Builder::new(out, total) { Some(b) => b, None => return 0 };
    let mut ok = true;
    let _ = manifest::parse(src, |svc: manifest::Service| {
        if !ok { return; }
        for d in 0..ndrop {
            if svc.name.len() == dropl[d] && svc.name == &drops[d][..dropl[d]] { return; }
        }
        let mut ifs: [manifest::Iface; manifest::MAX_IFACES] = [manifest::Iface { ty: 0, arg: 0 }; manifest::MAX_IFACES];
        let mut nif = 0usize;
        for k in 0..svc.ifaces.len() { if let Some(it) = svc.ifaces.get(k) { ifs[nif] = it; nif += 1; } }
        let mut provs: [&[u8]; manifest::MAX_IFACES] = [b""; manifest::MAX_IFACES];
        let mut npr = 0usize;
        for k in 0..svc.provides.len() { if let Some(x) = svc.provides.get(k) { provs[npr] = x; npr += 1; } }
        let mut wantv: [&[u8]; manifest::MAX_IFACES] = [b""; manifest::MAX_IFACES];
        let mut nwa = 0usize;
        for k in 0..svc.wants.len() { if let Some(x) = svc.wants.get(k) { wantv[nwa] = x; nwa += 1; } }
        let r = if svc.is_path {
            b.add_zone_named_ifaces_full(svc.zone, svc.name, svc.path, svc.need, svc.persist, &ifs[..nif], &provs[..npr], &wantv[..nwa])
        } else {
            b.add_zone_ifaces_full(svc.zone, svc.name, svc.need, svc.persist, svc.elf, &ifs[..nif], &provs[..npr], &wantv[..nwa])
        };
        if r.is_none() { ok = false; }
    });
    if !ok { return 0; }
    // New services: add=<name>:<path>[/persist]
    for a in 0..nadd {
        let spec = &adds[a][..addl[a]];
        let mut colon = spec.len();
        for i in 0..spec.len() { if spec[i] == b':' { colon = i; break; } }
        if colon >= spec.len() { return 0; }
        let name = &spec[..colon];
        let mut path = &spec[colon + 1..];
        let mut persist = false;
        if path.len() > 8 && &path[path.len() - 8..] == b"/persist" {
            persist = true; path = &path[..path.len() - 8];
        }
        if name.is_empty() || path.is_empty() { return 0; }
        if b.add_zone_named_ifaces_full(b"", name, path, manifest::CapNeed(0), persist, &[], &[], &[]).is_none() { return 0; }
    }
    let mut zspecs: [(&[u8], &[u8], &[u8]); MAX_SVC] = [(&b""[..], &b""[..], &b""[..]); MAX_SVC];
    for k in 0..nz { zspecs[k] = (&zn[k][..znl[k]], &zc[k][..zcl[k]], &zm[k][..zml[k]]); }
    if b.add_zones(&zspecs[..nz]).is_none() { return 0; }
    b.len()
}

fn main() -> ! {
    e::log(UP);
    let ctl = match e::endpoint_named(manifest::endpoint::CTL) {
        Some(x) => x,
        None => { e::log(NO_CTL); e::exit(1); }
    };
    // Parse argv.
    let mut args: [[u8; 96]; 8] = [[0u8; 96]; 8];
    let mut argn = [0usize; 8];
    let nargs = core::cmp::min(e::startup_arg_count(), 8);
    for i in 0..nargs { argn[i] = e::startup_argv(i, &mut args[i]); }
    if nargs == 0 {
        // Legacy demo fallback (boot image staged gen2 in the control page).
        e::log(NO_ARGV_FALLBACK);
        e::send(ctl, SWITCH);
        e::log(SWITCH_SENT);
        e::send(ctl, ROLLBACK);
        e::log(ROLLBACK_SENT);
        e::log(DONE);
        e::exit(0);
    }
    // Action = first token; tolerate a leading "switchctl" argv[0].
    let mut ai = 0usize;
    if nargs > 1 && eq(&args[0][..argn[0]], b"switchctl") { ai = 1; }
    let action: &[u8] = &args[ai][..argn[ai]];
    let mut root_buf = [0u8; 64];
    let mut root_len = read_env(b"ZONE_FS_ROOT", &mut root_buf);
    let mut path_buf = [0u8; 96];
    let mut path_len = 0usize;
    let mut set_specs: [&[u8]; 8] = [b""; 8];
    let mut nset = 0usize;
    let mut i = ai + 1;
    while i < nargs {
        let a = &args[i][..argn[i]];
        if eq(a, b"--root") && i + 1 < nargs {
            i += 1;
            let r = &args[i][..argn[i]];
            let m = core::cmp::min(r.len(), root_buf.len());
            root_buf[..m].copy_from_slice(&r[..m]); root_len = m;
        } else if eq(a, b"--set") && i + 1 < nargs {
            i += 1;
            if nset < set_specs.len() { set_specs[nset] = &args[i][..argn[i]]; nset += 1; }
        } else if !a.is_empty() && a[0] != b'-' && path_len == 0 {
            let m = core::cmp::min(a.len(), path_buf.len());
            path_buf[..m].copy_from_slice(&a[..m]); path_len = m;
        } else {
            e::log(BAD_ARGS); e::exit(2);
        }
        i += 1;
    }

    if eq(action, b"rollback") {
        e::send(ctl, ROLLBACK);
        e::log(ROLLBACK_SENT);
        e::log(DONE);
        e::exit(0);
    }
    if eq(action, b"reconcile") {
        e::send(ctl, RECONCILE);
        e::log(RECONCILE_SENT);
        e::log(DONE);
        e::exit(0);
    }
    let want_switch = eq(action, b"switch");
    let want_diff = eq(action, b"diff");
    if !want_switch && !want_diff && !eq(action, b"demo") {
        e::log(BAD_ARGS); e::exit(2);
    }
    if eq(action, b"demo") {
        e::send(ctl, SWITCH);
        e::send(ctl, ROLLBACK);
        e::log(DONE);
        e::exit(0);
    }

    // The control page: staged target manifest (init reads it on SWITCH).
    let ctl_slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"manifest-ctl") {
        Some(s) => s, None => { e::log(NO_PAGE); e::exit(1); }
    };
    let ctl_va = match e::map_shared(ctl_slot) {
        Some(v) => v, None => { e::log(NO_PAGE); e::exit(1); }
    };

    // Target manifest buffer: PATH from fs, else the control page content.
    let mut target = [0u8; PAGE_MAX];
    let mut tlen = 0usize;
    if path_len > 0 {
        let fs = match e::endpoint_named(b"fs-open-send") { Some(f) => f, None => { e::log(NO_FS); e::exit(1); } };
        let sess = if root_len > 0 && !eq(&root_buf[..root_len], b"/") {
            e::FsSession::open_root(fs, &root_buf[..root_len])
        } else {
            e::FsSession::open(fs)
        };
        let sess = match sess { Some(s) => s, None => { e::log(NO_FS); e::exit(1); } };
        let (buf, n) = match sess.try_read_all(&path_buf[..path_len]) {
            Ok(v) => v, Err(_) => { e::log(NO_CFG); e::exit(1); }
        };
        let sl = buf.as_slice();
        tlen = core::cmp::min(n, PAGE_MAX);
        target[..tlen].copy_from_slice(&sl[..tlen]);
    } else {
        tlen = scan_manifest_len(e::slice_at(ctl_va, PAGE_MAX));
        if tlen == 0 || tlen > PAGE_MAX { e::log(BAD_CFG); e::exit(1); }
        target[..tlen].copy_from_slice(e::slice_at(ctl_va, tlen));
    }
    let mut probe = [EMPTY_KEY; MAX_SVC];
    if keys_of(&target[..tlen], &mut probe).is_err() {
        e::log(BAD_CFG); e::exit(1);
    }
    // Apply --set edits.
    if nset > 0 {
        let mut out = [0u8; PAGE_MAX];
        let nl = apply_edits(&target[..tlen], tlen, &set_specs[..nset], &mut out);
        if nl == 0 || nl > PAGE_MAX { e::log(EDITED); e::exit(1); }
        target[..nl].copy_from_slice(&out[..nl]);
        tlen = nl;
        e::log(EDITED | (((tlen as u64) & 0xffff) << 16));
        if keys_of(&target[..tlen], &mut probe).is_err() { e::log(BAD_CFG); e::exit(1); }
    }

    // Current/live manifest for the diff: the region init owns ("live-manifest").
    let mut live_buf = [0u8; PAGE_MAX];
    let mut live_len = 0usize;
    if let Some(slot) = e::cap_slot_named(e::CAP_REGION, b"live-manifest") {
        if let Some(va) = e::region_map(slot) {
            let pages = e::region_pages(slot);
            let max = core::cmp::min(pages * 4096, PAGE_MAX);
            live_len = scan_manifest_len(e::slice_at(va, max));
            if live_len > 0 && live_len <= PAGE_MAX { live_buf[..live_len].copy_from_slice(e::slice_at(va, live_len)); }
        }
    }
    if live_len == 0 { e::log(NO_LIVE); e::exit(1); }
    let mut cur_k = [EMPTY_KEY; MAX_SVC];
    let mut tgt_k = [EMPTY_KEY; MAX_SVC];
    let ncur = keys_of(&live_buf[..live_len], &mut cur_k).unwrap_or(0);
    let ntgt = match keys_of(&target[..tlen], &mut tgt_k) { Ok(n) => n, Err(_) => { e::log(BAD_CFG); e::exit(1); } };
    let (added, removed, changed, same) = diff_services(&cur_k, ncur, &tgt_k, ntgt);
    let (za, zr, zs) = diff_zones(&live_buf[..live_len], &target[..tlen]);
    e::log(DIFF_DONE | ((added & 0xff) << 16) | ((removed & 0xff) << 24)
           | ((changed & 0xff) << 32) | ((same & 0xff) << 40));
    puts(b"switchctl: diff services +"); put_u64(added);
    puts(b" -"); put_u64(removed);
    puts(b" ~"); put_u64(changed);
    puts(b" ="); put_u64(same);
    puts(b" zones +"); put_u64(za);
    puts(b" -"); put_u64(zr);
    puts(b" ="); put_u64(zs);
    puts(b"\n");

    if want_diff {
        e::log(DONE);
        e::exit(0);
    }
    // switch: stage target into the control page, then signal init.
    if path_len > 0 || nset > 0 {
        if tlen > PAGE_MAX { e::log(STAGE_TOO_BIG); e::exit(1); }
        let dst = e::slice_at_mut(ctl_va, tlen);
        dst.copy_from_slice(&target[..tlen]);
    }
    e::send(ctl, SWITCH);
    e::log(SWITCH_SENT);
    e::log(DONE);
    e::exit(0)
}

e::easy_entry!(main);
