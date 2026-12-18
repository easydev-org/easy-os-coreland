//! subver — isolation verifier that runs inside a SUBZONE (a child zone created
//! by the parent zone's manager via OP_SUBZONE). It must get the SAME per-zone
//! isolation contract as a top-level zone:
//!   - a BADGED fs-open cap rooted at /z/sub (cannot read /z/b or /top.txt)
//!   - a BADGED per-zone TCP session cap with ACL allow-list port 9997
//!     (no raw net-device)
//!   - startup env ZONE=1 + ZONE_FS_ROOT=/z/sub
//! Marker 0x63F0 SUB_ISO_OK: bit0 ok, bit1 inside, bit2 escape, bit3 allow net,
//! bit4 deny net, bit5 env, bit6 no raw net-device.
#![no_std]
#![no_main]
use easyrt as e;

fn env_is(want: &[u8]) -> bool {
    let mut buf = [0u8; 64];
    for i in 0..e::startup_env_count() {
        let n = e::startup_env(i, &mut buf);
        if n == want.len() && &buf[..n] == want { return true; }
    }
    false
}

fn main() -> ! {
    e::log(0x63F1); // SUBVER_UP
    let mut root = [0u8; 64];
    let mut rl = 0usize;
    for i in 0..e::startup_env_count() {
        let mut tmp = [0u8; 64];
        let n = e::startup_env(i, &mut tmp);
        let s = &tmp[..n];
        if s.starts_with(b"ZONE_FS_ROOT=") {
            let p = &s[13..];
            let m = core::cmp::min(p.len(), 64);
            root[..m].copy_from_slice(&p[..m]);
            rl = m;
            break;
        }
    }
    let env_ok = env_is(b"ZONE=1") && rl == 6 && &root[..6] == b"/z/sub";
    let (mut inside_ok, mut escape_ok) = (false, false);
    if let Some(fe) = e::endpoint_named(b"fs-open-send") {
        if let Some(sess) = e::FsSession::open_root(fe, &root[..rl]) {
            inside_ok = match sess.try_read_all(b"/inside.txt") {
                Ok((b, n)) => n == 1 && b.as_slice()[0] == b'A',
                Err(_) => false,
            };
            let a = sess.try_read_all(b"/../b/inside.txt").is_err();
            let b = sess.try_read_all(b"/top.txt").is_err();
            escape_ok = a && b;
        }
    }
    let raw_net_dev = e::cap_slot_named(e::CAP_DEVICE, b"net-device").is_some();
    let (mut allow_net, mut deny_net) = (false, false);
    if let Some(open_ep) = e::endpoint_named(b"net-open-send") {
        // separate sessions: connect vs listen
        let c = e::TcpSession::open(open_ep).map(|t| { let r = t.connect([10, 0, 2, 2], 9997); t.close(); r }).unwrap_or(false);
        let l = e::TcpSession::open(open_ep).map(|t| { let r = t.listen(9997); t.close(); r }).unwrap_or(false);
        let dc = e::TcpSession::open(open_ep).map(|t| { let r = t.connect([10, 0, 2, 2], 9998); t.close(); r }).unwrap_or(true);
        let dl = e::TcpSession::open(open_ep).map(|t| { let r = t.listen(1); t.close(); r }).unwrap_or(true);
        allow_net = c && l;
        deny_net = !dc && !dl;
    }
    let ok = env_ok && inside_ok && escape_ok && allow_net && deny_net && !raw_net_dev;
    e::log(0x63F0 | ((ok as u64) << 16)
        | ((inside_ok as u64) << 17) | ((escape_ok as u64) << 18)
        | ((allow_net as u64) << 19) | ((deny_net as u64) << 20)
        | ((if env_ok { 1u64 } else { 0 }) << 21)
        | ((if raw_net_dev { 1u64 } else { 0 }) << 22));
    if ok { e::log(0x63AF); e::exit(0) } else { e::exit(1) }
}

e::easy_entry!(main);
