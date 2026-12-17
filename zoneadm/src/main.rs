//! zoneadm — dynamic zone creator (like `docker run`). Runs in the root zone with
//! the ZONE_ADMIN iface: it holds a SEND cap to init's control endpoint.
//!
//! It builds a SharedPage carrying [u64 name_len][zone name pad8][u64 frag_len]
//! [fragment pad8], sends CREATE_ZONE with that page as the transferred cap, then
//! later sends DESTROY_ZONE with the returned zone id in the high 32 bits.
//! Success marker: 0x63D0 ZONEADM_DONE.
#![no_std]
#![no_main]
use easyrt as e;

const CREATE_ZONE: u64 = 1004;
const DESTROY_ZONE: u64 = 1005;

const ZONE_NAME: &[u8] = b"dyn";
// Minimal v3 manifest fragment for the dynamic zone: echosrv2 (provides echo2)
// and zonever (the verifier that exercises the manager's dynamic spawn RPC).
// Each service record (v3): [name][zone=""][path][need][flags][n_ifaces]
// [provides count][names][wants count][names][elf_len=PATH_MARKER].
fn put_u64(buf: &mut [u8], off: usize, v: u64) -> usize {
    let b = v.to_le_bytes();
    let mut i = 0; while i < 8 { buf[off + i] = b[i]; i += 1; }
    off + 8
}
fn put_bytes(buf: &mut [u8], off: usize, s: &[u8]) -> usize {
    let pad = (s.len() + 7) & !7;
    let mut i = 0; while i < s.len() { buf[off + i] = s[i]; i += 1; }
    off + pad
}

fn build_fragment(buf: &mut [u8]) -> usize {
    // magic, version=3, count=2
    let mut o = 0usize;
    o = put_u64(buf, o, 0x4541_5359_4d46_5354);
    o = put_u64(buf, o, 3);
    o = put_u64(buf, o, 2);
    // service 1: srva, path /bin/echosrv2, provides echo2
    o = put_u64(buf, o, 4); o = put_bytes(buf, o, b"srva");
    o = put_u64(buf, o, 0); // zone ""
    let p = b"/bin/echosrv2";
    o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
    o = put_u64(buf, o, 0); // need
    o = put_u64(buf, o, 1); // persist
    o = put_u64(buf, o, 0); // n_ifaces
    o = put_u64(buf, o, 1); // provides count
    o = put_u64(buf, o, 5); o = put_bytes(buf, o, b"echo2");
    o = put_u64(buf, o, 0); // wants count
    o = put_u64(buf, o, u64::MAX); // PATH_MARKER
    // service 2: ver, path /bin/zonever, wants echo2, ifaces=[subzone-admin]
    o = put_u64(buf, o, 3); o = put_bytes(buf, o, b"ver");
    o = put_u64(buf, o, 0);
    let p = b"/bin/zonever";
    o = put_u64(buf, o, p.len() as u64); o = put_bytes(buf, o, p);
    o = put_u64(buf, o, 0); o = put_u64(buf, o, 0);
    // named interface list: [n_ifaces][name_len][name pad8][arg]
    o = put_u64(buf, o, 3);
    let inf = b"subzone-admin";
    o = put_u64(buf, o, inf.len() as u64); o = put_bytes(buf, o, inf);
    o = put_u64(buf, o, 0);
    let inf2 = b"fs-open-send";
    o = put_u64(buf, o, inf2.len() as u64); o = put_bytes(buf, o, inf2);
    o = put_u64(buf, o, 0);
    let inf3 = b"net-session";
    o = put_u64(buf, o, inf3.len() as u64); o = put_bytes(buf, o, inf3);
    o = put_u64(buf, o, 9999);
    o = put_u64(buf, o, 0); // provides
    o = put_u64(buf, o, 1); // wants count
    o = put_u64(buf, o, 5); o = put_bytes(buf, o, b"echo2");
    o = put_u64(buf, o, u64::MAX);
    // v3 zones section: 0 zones
    o = put_u64(buf, o, 0);
    o
}

fn main() -> ! {
    e::log(0x63C8); // ZONEADM_UP
    let ctl = match e::endpoint_named(manifest::endpoint::INIT_CTL) {
        Some(x) => x, None => { e::log(0x63C9); e::exit(1) }
    };
    let page = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
        Some(s) => s, None => { e::log(0x63CA); e::exit(1) }
    };
    let va = match e::map_shared(page) { Some(v) => v, None => { e::log(0x63CA); e::exit(1) } };
    let dst = unsafe { e::slice_at_mut(va, 4096) };
    // header: [u64 name_len][name pad8][u64 frag_len][fragment pad8]
    let nlen = ZONE_NAME.len();
    let mut hdr = 0usize;
    hdr = put_u64(dst, hdr, nlen as u64);
    hdr = put_bytes(dst, hdr, ZONE_NAME);
    let flen_off = hdr;
    hdr = put_u64(dst, hdr, 0);
    let frag_len = build_fragment(&mut dst[hdr..]);
    let _ = put_u64(dst, flen_off, frag_len as u64);
    // Send CREATE_ZONE with the fragment page cap.
    e::send_cap(ctl, CREATE_ZONE, page);
    e::log(0x63CB);
    // Give the dynamic zone's manager time to spawn its services and run zonever
    // (zonever itself sleeps ~300 ticks across its dynamic-spawn + subzone checks).
    e::sleep(5000);
    // Destroy the first dynamic zone (id 1) — kills the manager; kernel subtree-kill
    // reclaims the zone's services.
    e::send(ctl, DESTROY_ZONE | (1u64 << 32));
    e::sleep(50);
    e::log(0x63D0); // ZONEADM_DONE
    e::exit(0)
}

e::easy_entry!(main);
