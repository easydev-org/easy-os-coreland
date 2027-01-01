//! Host tests for the writable overlay (`vfsd::Overlay`) over a read-only
//! in-memory lower fs, plus the shared FsSession dispatcher on top.
#![cfg(test)]

use super::*;
use core::prelude::v1::*;
use std::string::String;
use std::format;
use std::vec;
use std::vec::Vec;
use std::boxed::Box;
use easy_svc::fs::{self, Lower, KIND_DIR, KIND_FILE, SESS_HDR};
use easy_svc::fsd::FsSession;
use easy_svc::ipc;
use easy_svc::session::Request;

/// Tiny read-only lower filesystem: fixed files and dirs in a table.
struct LowerMem {
    files: Vec<(&'static str, Vec<u8>)>,
    dirs: Vec<&'static str>,
    links: Vec<(&'static str, Vec<u8>)>,
}
impl Lower for LowerMem {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        if p == "/" || self.dirs.iter().any(|d| *d == p) { return Ok((KIND_DIR, 0)); }
        if let Some((_, d)) = self.files.iter().find(|(n, _)| *n == p) { return Ok((KIND_FILE, d.len() as u64)); }
        if let Some((_, t)) = self.links.iter().find(|(n, _)| *n == p) { return Ok((KIND_SYMLINK, t.len() as u64)); }
        Err(2)
    }
    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        match self.files.iter().find(|(n, _)| *n == p) {
            Some((_, d)) => {
                if off >= d.len() { return Ok(0); }
                let k = core::cmp::min(out.len(), d.len() - off);
                out[..k].copy_from_slice(&d[off..off + k]);
                Ok(k)
            }
            None => Err(2),
        }
    }
    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        match self.links.iter().find(|(n, _)| *n == p) {
            Some((_, t)) => { let k = core::cmp::min(out.len(), t.len()); out[..k].copy_from_slice(&t[..k]); Ok(k) }
            None => Err(2),
        }
    }
    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        let mut w = 0usize;
        let push = |out: &mut [u8], w: &mut usize, kind: u8, name: &str| -> bool {
            let n = name.as_bytes();
            if *w + 2 + n.len() > out.len() { return false; }
            out[*w] = kind; out[*w + 1] = n.len() as u8;
            out[*w + 2..*w + 2 + n.len()].copy_from_slice(n);
            *w += 2 + n.len();
            true
        };
        let mut entries: Vec<(u8, String)> = Vec::new();
        for (n, _) in &self.files {
            if fs::parent(n.as_bytes()) == path { entries.push((KIND_FILE, fs::basename(n.as_bytes()).iter().map(|&c| c as char).collect())); }
        }
        for n in &self.dirs {
            if *n != "/" && fs::parent(n.as_bytes()) == path { entries.push((KIND_DIR, fs::basename(n.as_bytes()).iter().map(|&c| c as char).collect())); }
        }
        for (n, _) in &self.links {
            if fs::parent(n.as_bytes()) == path { entries.push((KIND_SYMLINK, fs::basename(n.as_bytes()).iter().map(|&c| c as char).collect())); }
        }
        let _ = p;
        for (k, name) in entries { if !push(out, &mut w, k, &name) { break; } }
        Ok(w)
    }
}

fn lower() -> LowerMem {
    LowerMem {
        files: vec![("/etc/hosts", b"127.0.0.1 localhost\n".to_vec()), ("/hello", b"hello".to_vec())],
        dirs: vec!["/", "/etc"],
        links: vec![("/etc/link", b"hosts".to_vec())],
    }
}

fn arena() -> &'static mut [u8] { Box::leak(vec![0u8; 1 << 20].into_boxed_slice()) }
fn paths() -> &'static mut [u8] { Box::leak(vec![0u8; 64 * 1024].into_boxed_slice()) }

fn req(op: u32, arg: u32, word0: u64) -> Request {
    let mut w = [0u64; ipc::MSG_WORDS];
    w[0] = word0;
    Request { op, arg, words: w, nwords: 1, caps: [0; 3], ncaps: 0, badge: 1, info: 0 }
}
fn frame(path: &str, data: usize) -> Vec<u8> {
    let mut f = vec![0u8; SESS_HDR + data.max(64)];
    f[..path.len()].copy_from_slice(path.as_bytes());
    f
}

#[test]
fn read_through_to_lower() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    assert_eq!(ov.stat(b"/etc/hosts").unwrap(), (KIND_FILE, 20));
    let mut b = [0u8; 32];
    assert_eq!(ov.read_at(b"/etc/hosts", 0, &mut b).unwrap(), 20);
    assert_eq!(&b[..20], b"127.0.0.1 localhost\n");
    assert_eq!(ov.read_at(b"/etc/hosts", 10, &mut b).unwrap(), 10);
    assert_eq!(&b[..10], b"localhost\n");
    let mut t = [0u8; 16];
    let n = ov.readlink(b"/etc/link", &mut t).unwrap();
    assert_eq!(&t[..n], b"hosts");
    assert_eq!(ov.stat(b"/nope").unwrap_err(), easy_svc::errno::ENOENT);
    // readdir merges lower entries
    let mut d = [0u8; 128];
    let n = ov.readdir(b"/", &mut d).unwrap();
    let mut names = Vec::new();
    let mut o = 0;
    while o < n { let l = d[o + 1] as usize; names.push(String::from_utf8(d[o + 2..o + 2 + l].to_vec()).unwrap()); o += 2 + l; }
    names.sort();
    assert_eq!(names, vec!["etc", "hello"]);
}

#[test]
fn copy_on_write_and_whiteout() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    // write existing lower file -> copy up, lower untouched in later reads
    assert_eq!(ov.write_at(b"/hello", 0, b"HE").unwrap(), 2);
    assert_eq!(ov.stat(b"/hello").unwrap(), (KIND_FILE, 5));
    let mut b = [0u8; 16];
    assert_eq!(ov.read_at(b"/hello", 0, &mut b).unwrap(), 5);
    assert_eq!(&b[..5], b"HEllo");
    // create new file
    assert_eq!(ov.write_at(b"/new", 0, b"abc").unwrap(), 3);
    assert_eq!(ov.stat(b"/new").unwrap(), (KIND_FILE, 3));
    // append past end with zero fill
    assert_eq!(ov.write_at(b"/new", 5, b"z").unwrap(), 1);
    assert_eq!(ov.read_at(b"/new", 0, &mut b).unwrap(), 6);
    assert_eq!(&b[..6], b"abc\0\0z");
    // truncate down and extend
    ov.truncate(b"/new", 2).unwrap();
    assert_eq!(ov.stat(b"/new").unwrap().1, 2);
    ov.truncate(b"/new", 4).unwrap();
    assert_eq!(ov.read_at(b"/new", 0, &mut b).unwrap(), 4);
    assert_eq!(&b[..4], b"ab\0\0");
    // unlink a lower file -> hidden (whiteout), still in lower but invisible
    ov.unlink(b"/etc/hosts").unwrap();
    assert_eq!(ov.stat(b"/etc/hosts").unwrap_err(), easy_svc::errno::ENOENT);
    assert_eq!(ov.stat(b"/hello").unwrap().1, 5);
    // readdir /etc no longer lists hosts
    let mut d = [0u8; 128];
    let n = ov.readdir(b"/etc", &mut d).unwrap();
    let mut names = Vec::new();
    let mut o = 0;
    while o < n { let l = d[o + 1] as usize; names.push(String::from_utf8(d[o + 2..o + 2 + l].to_vec()).unwrap()); o += 2 + l; }
    assert_eq!(names, vec!["link"]);
    // recreate a deleted lower file
    assert_eq!(ov.write_at(b"/etc/hosts", 0, b"x").unwrap(), 1);
    assert_eq!(ov.stat(b"/etc/hosts").unwrap(), (KIND_FILE, 1));
    // mkdir/unlink dirs
    ov.mkdir(b"/etc/newdir").unwrap();
    assert_eq!(ov.stat(b"/etc/newdir").unwrap().0, KIND_DIR);
    assert_eq!(ov.mkdir(b"/etc/newdir").unwrap_err(), easy_svc::errno::EEXIST);
    assert_eq!(ov.unlink(b"/etc").unwrap_err(), easy_svc::errno::ENOTEMPTY);
    ov.unlink(b"/etc/newdir").unwrap();
    assert_eq!(ov.stat(b"/etc/newdir").unwrap_err(), easy_svc::errno::ENOENT);
    // rename in overlay
    assert_eq!(ov.write_at(b"/a", 0, b"data").unwrap(), 4);
    ov.rename(b"/a", b"/b").unwrap();
    assert_eq!(ov.stat(b"/a").unwrap_err(), easy_svc::errno::ENOENT);
    let mut bb = [0u8; 8];
    assert_eq!(ov.read_at(b"/b", 0, &mut bb).unwrap(), 4);
    assert_eq!(&bb[..4], b"data");
}

#[test]
fn chmod_statfs_and_persistence() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    // default mode of an overlay file is 0o644; chmod changes it
    ov.write_at(b"/m", 0, b"x").unwrap();
    assert_eq!(ov.mode_of(b"/m"), Some(0o644));
    ov.chmod(b"/m", 0o600).unwrap();
    assert_eq!(ov.mode_of(b"/m"), Some(0o600));
    // chmod a lower file copies it up and stores the mode
    ov.chmod(b"/hello", 0o640).unwrap();
    assert_eq!(ov.mode_of(b"/hello"), Some(0o640));
    let mut b = [0u8; 8];
    assert_eq!(ov.read_at(b"/hello", 0, &mut b).unwrap(), 5);
    assert_eq!(&b[..5], b"hello");
    // missing path
    assert_eq!(ov.chmod(b"/nope", 0o600).unwrap_err(), easy_svc::errno::ENOENT);
    // statfs: free bytes + entry counts are consistent
    let total = ov.statfs_field(0);
    let used = ov.statfs_field(1);
    let free = ov.statfs_field(2);
    assert_eq!(total, used + free);
    assert_eq!(ov.statfs_field(3), 2);
    assert_eq!(ov.statfs_field(4), MAX_ENTRIES as u64);
    // CUBELAYER1 dump carries the chmod mode and restore replays it
    let mut dump = vec![0u8; 4096];
    let n = ov.dump_upper(&mut dump);
    assert!(n > 14);
    // find the /m record and check mode 0o100600
    let cnt = u32::from_le_bytes(dump[10..14].try_into().unwrap()) as usize;
    let mut o = 14usize;
    let mut saw = false;
    for _ in 0..cnt {
        let pl = u16::from_le_bytes(dump[o..o + 2].try_into().unwrap()) as usize; o += 2;
        let path = &dump[o..o + pl]; o += pl;
        let kind = dump[o]; o += 1;
        let mode = u32::from_le_bytes(dump[o..o + 4].try_into().unwrap()); o += 4;
        let dl = u32::from_le_bytes(dump[o..o + 4].try_into().unwrap()) as usize; o += 4 + dl;
        if path == b"/m" && kind == KIND_FILE && mode == 0o100600 { saw = true; }
    }
    assert!(saw, "CUBELAYER1 should carry the chmod mode");
}

#[test]
fn flock_and_quota() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    ov.write_at(b"/f", 0, b"abc").unwrap();
    // shared locks from two owners coexist
    assert_eq!(ov.flock(b"/f", 1, 1).unwrap(), 0);
    assert_eq!(ov.flock(b"/f", 2, 1).unwrap(), 0);
    // exclusive conflicts with shared
    assert_eq!(ov.flock(b"/f", 3, 2).unwrap_err(), easy_svc::errno::EAGAIN);
    // unlock owner 1 and 2, then exclusive succeeds
    assert_eq!(ov.flock(b"/f", 1, 3).unwrap(), 0);
    assert_eq!(ov.flock(b"/f", 2, 3).unwrap(), 0);
    assert_eq!(ov.flock(b"/f", 3, 2).unwrap(), 0);
    // another owner's shared conflicts with exclusive
    assert_eq!(ov.flock(b"/f", 4, 1).unwrap_err(), easy_svc::errno::EAGAIN);
    // same owner can upgrade/downgrade
    assert_eq!(ov.flock(b"/f", 3, 1).unwrap(), 0);
    // missing path -> ENOENT
    assert_eq!(ov.flock(b"/nope", 1, 1).unwrap_err(), easy_svc::errno::ENOENT);
    // quota: bytes limit blocks growth (ENOSPC) while under the limit works
    assert_eq!(ov.quota(0, 4096), 4096);
    assert_eq!(ov.quota(0, 0), 4096); // limit 0 = query: returns the effective limit
    let big = vec![0u8; 8192];
    assert_eq!(ov.write_at(b"/big", 0, &big).unwrap_err(), easy_svc::errno::ENOSPC);
    // entry quota: limit to the current entry count, a new entry is refused
    let used = ov.entries.iter().filter(|e| e.used).count() as u64;
    assert_eq!(ov.quota(1, used), used);
    assert_eq!(ov.write_at(b"/another", 0, b"x").unwrap_err(), easy_svc::errno::ENOSPC);
    assert_eq!(ov.quota(1, 0), used); // query only
    assert_eq!(ov.quota(0, 0), 4096);
}

#[test]
fn fs_session_through_overlay() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    let mut s = FsSession::new();
    let mut f = frame("/etc/hosts", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_STAT, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(fs::decode_stat(r.value()), (KIND_FILE, 20));
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_READ, 32, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 20);
    assert_eq!(&f[SESS_HDR..SESS_HDR + 20], b"127.0.0.1 localhost\n");
    // WRITE through the protocol + readback
    let mut f = frame("/etc/hosts", 64);
    f[SESS_HDR..SESS_HDR + 5].copy_from_slice(b"10.0.");
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_WRITE, 5, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 5);
    let mut f = frame("/etc/hosts", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_READ, 64, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 20);
    assert_eq!(&f[SESS_HDR..SESS_HDR + 5], b"10.0.");
    // SET_ROOT /etc -> /hosts resolves
    let mut f = frame("/etc", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_SET_ROOT, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 1);
    let mut f = frame("/hosts", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_SIZE, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 20);
    // MKDIR / RENAME / UNLINK through protocol
    let mut f = frame("/d", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_MKDIR, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 0);
    let mut f = frame("/hosts", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_UNLINK, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 0);
    assert_eq!(ov.stat(b"/etc/hosts").unwrap_err(), easy_svc::errno::ENOENT);
    // create a file through the protocol in the new dir
    let mut f = frame("/d/f.txt", 64);
    f[SESS_HDR..SESS_HDR + 2].copy_from_slice(b"ok");
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_WRITE, 2, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 2);
    assert_eq!(ov.stat(b"/etc/d/f.txt").unwrap(), (KIND_FILE, 2));
}

#[test]
fn overlay_scales_to_desktop_workload_and_dumps() {
    // Issue #16: >200 overlay entries with >10 KiB of paths (a real XFCE
    // desktop session reached 201 entries / ~400 KB / 29 whiteouts).
    let big_arena = Box::leak(vec![0u8; 4 << 20].into_boxed_slice());
    let big_paths = Box::leak(vec![0u8; 64 * 1024].into_boxed_slice());
    let mut ov = Overlay::new(lower(), big_arena, big_paths);
    // 300 nested paths (~60 bytes each => ~18 KiB of path storage).
    for i in 0..300u32 {
        let p = format!("/sys/devices/pci0000:00/0000:00:02.0/drm/renderD{:03}/entry{:03}", i % 16, i);
        let mut d = [0u8; 8];
        d[..4].copy_from_slice(&i.to_le_bytes());
        // Create the parent chain in the overlay first (desktop synthetic
        // /sys tree is created by mkdir through vfsd).
        let mut parent = String::new();
        for comp in p.split('/').skip(1).take(6) {
            parent.push('/'); parent.push_str(comp);
            let _ = ov.mkdir(parent.as_bytes());
        }
        assert_eq!(ov.write_at(p.as_bytes(), 0, &d).unwrap(), 8, "entry {}", i);
    }
    assert_eq!(ov.stat(b"/sys/devices/pci0000:00/0000:00:02.0/drm/renderD005/entry005").unwrap().1, 8);
    // Unlink frees both path and data space; creating new entries reuses it.
    for i in 0..100u32 {
        let p = format!("/sys/devices/pci0000:00/0000:00:02.0/drm/renderD{:03}/entry{:03}", i % 16, i);
        ov.unlink(p.as_bytes()).unwrap();
    }
    ov.mkdir(b"/tmp").unwrap();
    for i in 0..100u32 {
        let p = format!("/tmp/reuse{:03}", i);
        assert_eq!(ov.write_at(p.as_bytes(), 0, b"reused").unwrap(), 6);
    }
    // Whiteout of a lower file is recorded and exported in the dump.
    ov.unlink(b"/etc/hosts").unwrap();
    // Dump as CUBELAYER1 and parse the same way the easy-os-zone image builder does.
    let mut out = vec![0u8; 64 * 1024];
    let n = ov.dump_upper(&mut out);
    assert!(n > 14);
    assert_eq!(&out[0..10], b"CUBELAYER1");
    let count = u32::from_le_bytes(out[10..14].try_into().unwrap()) as usize;
    let mut o = 14usize;
    let mut seen_hosts_whiteout = false;
    let mut seen_reuse = false;
    for _ in 0..count {
        let pl = u16::from_le_bytes(out[o..o + 2].try_into().unwrap()) as usize; o += 2;
        let path = &out[o..o + pl]; o += pl;
        let kind = out[o]; o += 1;
        let _mode = u32::from_le_bytes(out[o..o + 4].try_into().unwrap()); o += 4;
        let dl = u32::from_le_bytes(out[o..o + 4].try_into().unwrap()) as usize; o += 4;
        let data = &out[o..o + dl]; o += dl;
        if path == b"/etc/hosts" { assert_eq!(kind, easy_svc::fs::KIND_WHITEOUT); assert_eq!(dl, 0); seen_hosts_whiteout = true; }
        if path == b"/tmp/reuse000" { assert_eq!(kind, KIND_FILE); assert_eq!(data, b"reused"); seen_reuse = true; }
    }
    assert!(seen_hosts_whiteout && seen_reuse);
    assert_eq!(o, n);
    // Too-small output buffer reports 0 (ENOSPC at the FsSession layer).
    let mut tiny = [0u8; 32];
    assert_eq!(ov.dump_upper(&mut tiny), 0);
}

#[test]
fn dump_overlay_through_fs_session() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    ov.write_at(b"/etc/newfile", 0, b"data").unwrap();
    let mut s = FsSession::new();
    let mut f = frame("/", 4096);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_DUMP_OVERLAY, 4096, 0), f.as_mut_ptr(), f.len()) };
    let n = r.value() as usize;
    assert!(n > 14);
    assert_eq!(&f[SESS_HDR..SESS_HDR + 10], b"CUBELAYER1");
    // A non-overlay backend returns ENOSYS.
    let mut plain = lower();
    let r = unsafe { s.handle(&mut plain, &req(fs::OP_DUMP_OVERLAY, 4096, 0), f.as_mut_ptr(), f.len()) };
    assert!(r.is_err());
    assert_eq!(r.errno(), easy_svc::errno::ENOSYS);
}

#[test]
fn symlink_create_readlink_stat_and_dump() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    // Create a symlink and read it back; stat reports KIND_SYMLINK.
    ov.symlink(b"/etc/alias", b"hosts").unwrap();
    assert_eq!(ov.stat(b"/etc/alias").unwrap().0, easy_svc::fs::KIND_SYMLINK);
    let mut t = [0u8; 16];
    let n = ov.readlink(b"/etc/alias", &mut t).unwrap();
    assert_eq!(&t[..n], b"hosts");
    // Existing path (overlay or lower) -> EEXIST.
    assert_eq!(ov.symlink(b"/etc/alias", b"x").unwrap_err(), easy_svc::errno::EEXIST);
    assert_eq!(ov.symlink(b"/etc/hosts", b"x").unwrap_err(), easy_svc::errno::EEXIST);
    // Missing / non-directory parent -> ENOENT / ENOTDIR.
    assert_eq!(ov.symlink(b"/nodir/l", b"x").unwrap_err(), easy_svc::errno::ENOENT);
    assert_eq!(ov.symlink(b"/etc/hosts/l", b"x").unwrap_err(), easy_svc::errno::ENOTDIR);
    // Symlink appears in readdir and in the CUBELAYER1 dump.
    let mut d = [0u8; 128];
    let dn = ov.readdir(b"/etc", &mut d).unwrap();
    let mut found = false;
    let mut o = 0usize;
    while o < dn {
        let k = d[o]; let l = d[o + 1] as usize;
        if &d[o + 2..o + 2 + l] == b"alias" && k == easy_svc::fs::KIND_SYMLINK { found = true; }
        o += 2 + l;
    }
    assert!(found);
    let mut dump = vec![0u8; 4096];
    let n = ov.dump_upper(&mut dump);
    assert!(n > 14);
    assert!(dump[..n].windows(5).any(|w| w == b"alias"));
    // Directory rename (issue #22): create /d1/f, rename to /d2, check /d2/f.
    ov.mkdir(b"/d1").unwrap();
    ov.write_at(b"/d1/f", 0, b"hello").unwrap();
    ov.rename(b"/d1", b"/d2").unwrap();
    assert_eq!(ov.stat(b"/d1").unwrap_err(), easy_svc::errno::ENOENT);
    assert_eq!(ov.stat(b"/d2").unwrap().0, KIND_DIR);
    let mut b = [0u8; 8];
    assert_eq!(ov.read_at(b"/d2/f", 0, &mut b).unwrap(), 5);
    assert_eq!(&b[..5], b"hello");
}

#[test]
fn symlink_through_fs_session() {
    let mut ov = Overlay::new(lower(), arena(), paths());
    let mut s = FsSession::new();
    let mut f = frame("/etc/alias", 64);
    f[SESS_HDR..SESS_HDR + 5].copy_from_slice(b"hosts");
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_SYMLINK, 5, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 0);
    let mut f = frame("/etc/alias", 64);
    let r = unsafe { s.handle(&mut ov, &req(fs::OP_READLINK, 64, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 5);
    assert_eq!(&f[SESS_HDR..SESS_HDR + 5], b"hosts");
    // A non-overlay backend returns EROFS.
    let mut plain = lower();
    let mut f = frame("/x", 64);
    f[SESS_HDR..SESS_HDR + 1].copy_from_slice(b"y");
    let r = unsafe { s.handle(&mut plain, &req(fs::OP_SYMLINK, 1, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.errno(), easy_svc::errno::EROFS);
}

// ---- persistence (POSIX gap 10.2): overlay sync/restore to a writable lower ----

/// Writable lower (e.g. minixfsd) for the persist round-trip: an in-memory
/// file table that supports write_at/truncate.
struct WritableLower {
    files: Vec<(&'static str, Vec<u8>)>,
    dirs: Vec<&'static str>,
}
impl Lower for WritableLower {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        if p == "/" || self.dirs.iter().any(|d| *d == p) { return Ok((KIND_DIR, 0)); }
        if let Some((_, d)) = self.files.iter().find(|(n, _)| *n == p) { return Ok((KIND_FILE, d.len() as u64)); }
        Err(2)
    }
    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        match self.files.iter().find(|(n, _)| *n == p) {
            Some((_, d)) => {
                if off >= d.len() { return Ok(0); }
                let k = core::cmp::min(out.len(), d.len() - off);
                out[..k].copy_from_slice(&d[off..off + k]);
                Ok(k)
            }
            None => Err(2),
        }
    }
    fn readlink(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Err(22) }
    fn readdir(&mut self, _p: &[u8], _o: &mut [u8]) -> Result<usize, u32> { Ok(0) }
    fn write_at(&mut self, path: &[u8], off: usize, data: &[u8]) -> Result<usize, u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        if let Some((_, d)) = self.files.iter_mut().find(|(n, _)| *n == p) {
            if d.len() < off + data.len() { d.resize(off + data.len(), 0); }
            d[off..off + data.len()].copy_from_slice(data);
            return Ok(data.len());
        }
        // New file: reuse the first static name slot (test convenience).
        self.files.push(("/upper.img", { let mut v = vec![0u8; off]; v.extend_from_slice(data); v }));
        Ok(data.len())
    }
    fn truncate(&mut self, path: &[u8], len: usize) -> Result<(), u32> {
        let p = core::str::from_utf8(path).map_err(|_| 2u32)?;
        match self.files.iter_mut().find(|(n, _)| *n == p) { Some((_, d)) => { d.resize(len, 0); Ok(()) }, None => Err(2) }
    }
    fn mkdir(&mut self, _p: &[u8]) -> Result<(), u32> { Ok(()) }
}

#[test]
fn overlay_sync_restore_roundtrip() {
    // Overlay over a read-only lower: write a file, then sync it to a
    // persistent (writable) lower, then restore into a fresh overlay.
    // The overlay's lower is the writable persistent backend (e.g. minixfsd).
    let mut ov = Overlay::new(WritableLower { files: vec![], dirs: vec!["/"] }, arena(), paths());
    ov.write_at(b"/note.txt", 0, b"persist me").unwrap();
    let mut scratch = vec![0u8; 64 * 1024];
    let n = ov.sync_to_lower(b"/upper.img", 123, &mut scratch).unwrap();
    assert!(n > 14);
    assert_eq!(ov.lower.files.len(), 1);
    // Restore into a fresh overlay over the same persistent lower (the
    // persisted file is on the lower, shared across reboots).
    let persisted: Vec<(&'static str, Vec<u8>)> = ov.lower.files.iter().map(|(n, d)| (*n, d.clone())).collect();
    let mut ov2 = Overlay::new(WritableLower { files: persisted, dirs: vec!["/"] }, arena(), paths());
    let applied = ov2.restore_from_lower(b"/upper.img", &mut scratch).unwrap();
    assert_eq!(applied, 1);
    let (kind, sz) = ov2.stat(b"/note.txt").unwrap();
    assert_eq!(kind, KIND_FILE);
    assert_eq!(sz, 10);
    let mut b = [0u8; 10];
    assert_eq!(ov2.read_at(b"/note.txt", 0, &mut b).unwrap(), 10);
    assert_eq!(&b, b"persist me");
}
