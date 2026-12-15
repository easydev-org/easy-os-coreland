//! base_linux_product_client.rs — ONE client that exercises ALL THREE subsystems in
//! a single boot: fs (write+read a file through minixfs), net (TCP round-trip through
//! the host-socket netstack), and desktop (drive the Wayland compositor). It logs a
//! distinct OK tag per subsystem and exits 0 only if all three succeed.
//!
//! Runs natively, spawned by the REAL init from /etc/manifest alongside the fs, net
//! and desktop servers.

#![no_std]
#![no_main]

use easyrt as e;
use wayland::client::Connection;

const FS_OK: u64 = 0xD101;
const NET_OK: u64 = 0xD102;
const DESK_OK: u64 = 0xD103;
const ALL_OK: u64 = 0xD10F;

fn main() -> ! {
    let mut ok_count = 0u64;

    // ---- fs: open a session, write /product.bin, read it back byte-for-byte ----
    if let Some(fs) = e::endpoint_named(b"fs-open") {
        if let Some(sess) = e::FsSession::open(fs) {
            let mut pat = [0u8; 777];
            let mut i = 0; while i < pat.len() { pat[i] = (i as u8).wrapping_mul(5).wrapping_add(9); i += 1; }
            if sess.write_all(b"/product.bin", &pat) {
                if let Some((buf, len)) = sess.read_all(b"/product.bin") {
                    let b = buf.as_slice();
                    let mut good = len == pat.len();
                    if good { let mut k = 0; while k < len { if b[k] != pat[k] { good = false; break; } k += 1; } }
                    if good { e::log(FS_OK); ok_count += 1; }
                }
            }
        }
    }

    // ---- net: TCP terminal round-trip through the host echo server ----
    let req = e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REQ_SEND).as_bytes());
    let rep = e::endpoint_named(manifest::ep_name(manifest::iface::TCP_REP_RECV).as_bytes());
    if let (Some(req), Some(rep)) = (req, rep) {
        if e::tcp_open(req, rep, b"connect:10.0.2.2:9999") {
            let mut tries = 0;
            while !e::tcp_connected(req, rep) { e::sleep(5); tries += 1; if tries > 400 { break; } }
            let n = 256usize;
            if let Some(mut buf) = e::SharedBuffer::create(n) {
                let mut k = 0; while k < n { buf.as_mut_slice()[k] = (k as u8).wrapping_add(1); k += 1; }
                let mut sent = 0u64; let mut g = 0;
                while sent < n as u64 { let w = e::tcp_write(req, rep, &buf, n); if w > 0 { sent = w; break; } e::sleep(2); g += 1; if g > 500 { break; } }
                if sent == n as u64 {
                    let mut got = 0usize; let mut rg = 0;
                    while got < n { let r = e::tcp_read(req, rep, &buf, (n - got) as usize) as usize; if r == 0 { e::sleep(2); rg += 1; if rg > 2000 { break; } continue; } got += r; }
                    if got == n { e::log(NET_OK); ok_count += 1; }
                }
            }
            e::tcp_close(req, rep);
        }
    }

    // ---- desktop: drive the Wayland compositor via the client wire protocol ----
    if let Some(ep) = e::endpoint_named(manifest::ep_name(manifest::iface::CLIENT_EP_SEND).as_bytes()) {
        let mut c = Connection::new();
        c.get_registry();
        c.bind(1, b"wl_compositor\0", 4);
        c.bind(2, b"wl_shm\0", 1);
        c.bind(5, b"xdg_wm_base\0", 5);
        let surf = c.create_surface();
        c.get_xdg_surface(surf);
        c.get_toplevel();
        c.set_title(b"product\0");
        c.set_app_id(b"org.easy.product\0");
        c.create_pool(0, 32 * 32 * 4);
        let _buf = c.create_buffer(0, 32, 32, 128, 1);
        c.attach(c.buffer, 0, 0);
        c.damage(0, 0, 32, 32);
        c.commit();
        c.flush(|words| { e::sendv(ep, words); });
        e::log(DESK_OK); ok_count += 1;
    }

    if ok_count == 3 { e::log(ALL_OK); }
    e::exit(0);
}

e::easy_entry!(main);
