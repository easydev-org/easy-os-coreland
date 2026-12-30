//! Host tests for the Minix v1 backend and the shared FsSession dispatcher.
#![cfg(test)]

use super::{BlockDev, MinixFs};
use core::prelude::v1::*;
use std::string::String;
use std::vec;
use std::vec::Vec;
use easy_svc::fs::{self, Lower, KIND_DIR, KIND_FILE, SESS_HDR};
use easy_svc::fsd::FsSession;
use easy_svc::ipc;
use easy_svc::session::Request;

const BS: usize = 1024;
const NB: usize = 128;

struct MemDev { blocks: Vec<[u8; BS]> }
impl BlockDev for MemDev {
    fn read_block(&mut self, blk: u32, out: &mut [u8; BS]) -> bool {
        match self.blocks.get(blk as usize) { Some(b) => { *out = *b; true }, None => false }
    }
    fn write_block(&mut self, blk: u32, data: &[u8; BS]) -> bool {
        match self.blocks.get_mut(blk as usize) { Some(b) => { *b = *data; true }, None => false }
    }
}

fn wr16(b: &mut [u8], o: usize, v: u16) { b[o..o + 2].copy_from_slice(&v.to_le_bytes()); }
fn wr32(b: &mut [u8], o: usize, v: u32) { b[o..o + 4].copy_from_slice(&v.to_le_bytes()); }
fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }

fn dirent(blocks: &mut Vec<[u8; BS]>, blk: usize, slot: usize, ino: u16, name: &[u8]) {
    let o = slot * 32;
    wr16(&mut blocks[blk], o, ino);
    let n = name.len();
    blocks[blk][o + 2..o + 2 + n].copy_from_slice(name);
}

/// 128-block image, imap@2, zmap@3, inode table@4, firstdata=7.
/// Contains /hello.txt ("hello") and /dir/ (empty).
fn image() -> MemDev {
    let mut blocks = vec![[0u8; BS]; NB];
    {
        let sb = &mut blocks[1];
        wr16(sb, 0, 32);
        wr16(sb, 2, NB as u16);
        wr16(sb, 4, 1);
        wr16(sb, 6, 1);
        wr16(sb, 8, 7);
        wr16(sb, 10, 0);
        wr32(sb, 12, 0x1008_1D00);
        wr16(sb, 16, 0x138F);
    }
    blocks[2][0] = 0b0000_1110; // inodes 1,2,3 used
    blocks[3][0] = 0b0000_1110; // zones 7,8,9 used
    {
        let b = &mut blocks[4][0..32];
        wr16(b, 0, 0o040755); wr32(b, 4, 4 * 32); b[13] = 2; wr16(b, 14, 7);
    }
    {
        let b = &mut blocks[4][32..64];
        wr16(b, 0, 0o100644); wr32(b, 4, 5); b[13] = 1; wr16(b, 14, 8);
    }
    {
        let b = &mut blocks[4][64..96];
        wr16(b, 0, 0o040755); wr32(b, 4, 2 * 32); b[13] = 2; wr16(b, 14, 9);
    }
    dirent(&mut blocks, 7, 0, 1, b".");
    dirent(&mut blocks, 7, 1, 1, b"..");
    dirent(&mut blocks, 7, 2, 2, b"hello.txt");
    dirent(&mut blocks, 7, 3, 3, b"dir");
    dirent(&mut blocks, 9, 0, 3, b".");
    dirent(&mut blocks, 9, 1, 1, b"..");
    blocks[8][..5].copy_from_slice(b"hello");
    MemDev { blocks }
}

fn open() -> MinixFs<MemDev> {
    MinixFs::new(image()).expect("valid minix image")
}

fn req(op: u32, arg: u32, word0: u64) -> Request {
    let mut w = [0u64; ipc::MSG_WORDS];
    w[0] = word0;
    Request { op, arg, words: w, nwords: 1, caps: [0; 3], ncaps: 0, badge: 7, info: 0 }
}
fn frame(path: &str, data: usize) -> Vec<u8> {
    let mut f = vec![0u8; SESS_HDR + data.max(64)];
    f[..path.len()].copy_from_slice(path.as_bytes());
    f
}

#[test]
fn format_and_write() {
    // Format a blank 64-block device, write a file, read it back.
    let dev = MemDev { blocks: vec![[0u8; BS]; 64] };
    let mut fs = MinixFs::format(dev, 64).expect("format");
    let data = b"hello minix\n";
    assert_eq!(fs.write_at(b"/hello.txt", 0, data), Ok(data.len()));
    let mut out = [0u8; 32];
    assert_eq!(fs.read_at(b"/hello.txt", 0, &mut out), Ok(data.len()));
    assert_eq!(&out[..data.len()], data);
    assert!(fs.mkdir(b"/sub").is_ok());
    assert_eq!(fs.stat(b"/sub").unwrap().0, KIND_DIR);
    assert!(fs.unlink(b"/hello.txt").is_ok());
    assert!(fs.stat(b"/hello.txt").is_err());
}

#[test]
fn chmod_sets_permission_bits() {
    let mut m = open();
    assert!(m.chmod(b"/hello.txt", 0o600).is_ok());
    let ib = m.read_inode(2).unwrap();
    assert_eq!(rd16(&ib, 0) & 0o170000, 0o100000);
    assert_eq!(rd16(&ib, 0) & 0o7777, 0o600);
    // chmod on a missing path is ENOENT.
    assert_eq!(m.chmod(b"/nope", 0o644), Err(easy_svc::errno::ENOENT));
}

#[test]
fn mount_and_read() {
    let mut m = open();
    assert_eq!(m.geometry(), (32, NB));
    assert_eq!(m.stat(b"/").unwrap(), (KIND_DIR, 4 * 32));
    assert_eq!(m.stat(b"/hello.txt").unwrap(), (KIND_FILE, 5));
    assert_eq!(m.stat(b"/dir").unwrap(), (KIND_DIR, 2 * 32));
    assert_eq!(m.stat(b"/missing").unwrap_err(), easy_svc::errno::ENOENT);
    let mut buf = [0u8; 16];
    assert_eq!(m.read_at(b"/hello.txt", 0, &mut buf).unwrap(), 5);
    assert_eq!(&buf[..5], b"hello");
    assert_eq!(m.read_at(b"/dir", 0, &mut buf).unwrap_err(), easy_svc::errno::EISDIR);
    let mut names = [0u8; 128];
    let n = m.readdir(b"/", &mut names).unwrap();
    let mut got = Vec::new();
    let mut o = 0;
    while o < n {
        let l = names[o + 1] as usize;
        got.push(String::from_utf8(names[o + 2..o + 2 + l].to_vec()).unwrap());
        o += 2 + l;
    }
    got.sort();
    assert_eq!(got, vec!["dir", "hello.txt"]);
}

#[test]
fn create_write_read_truncate() {
    let mut m = open();
    assert_eq!(m.write_at(b"/new.txt", 0, b"abcdef").unwrap(), 6);
    assert_eq!(m.stat(b"/new.txt").unwrap(), (KIND_FILE, 6));
    let mut b = [0u8; 16];
    assert_eq!(m.read_at(b"/new.txt", 2, &mut b).unwrap(), 4);
    assert_eq!(&b[..4], b"cdef");
    assert_eq!(m.write_at(b"/new.txt", 0, b"XY").unwrap(), 2);
    assert_eq!(m.read_at(b"/new.txt", 0, &mut b).unwrap(), 6);
    assert_eq!(&b[..6], b"XYcdef");
    m.truncate(b"/new.txt", 3).unwrap();
    assert_eq!(m.stat(b"/new.txt").unwrap().1, 3);
    m.truncate(b"/new.txt", 8).unwrap();
    assert_eq!(m.read_at(b"/new.txt", 0, &mut b).unwrap(), 8);
    assert_eq!(&b[..8], b"XYc\0\0\0\0\0");
}

#[test]
fn multi_block_and_indirect() {
    let mut dev = image();
    dev.blocks.resize(1024, [0u8; BS]);
    wr16(&mut dev.blocks[1][2..4], 0, 1024);
    let mut m = MinixFs::new(dev).unwrap();
    // 300 KiB: direct + single-indirect + double-indirect zones.
    let data: Vec<u8> = (0..300 * 1024).map(|i| (i % 251) as u8).collect();
    assert_eq!(m.write_at(b"/big", 0, &data).unwrap(), data.len());
    assert_eq!(m.stat(b"/big").unwrap(), (KIND_FILE, data.len() as u64));
    let mut out = vec![0u8; data.len()];
    assert_eq!(m.read_at(b"/big", 0, &mut out).unwrap(), out.len());
    assert_eq!(out, data);
    let mut tail = [0u8; 16];
    assert_eq!(m.read_at(b"/big", 300 * 1024 - 16, &mut tail).unwrap(), 16);
    assert_eq!(&tail, &data[data.len() - 16..]);
    assert_eq!(m.write_at(b"/big", 0, b"small").unwrap(), 5);
    m.truncate(b"/big", 5).unwrap();
    assert_eq!(m.read_at(b"/big", 0, &mut out).unwrap(), 5);
    assert_eq!(&out[..5], b"small");
    for i in 0..20 {
        let name = std::format!("/f{i}");
        assert_eq!(m.write_at(name.as_bytes(), 0, &data[..4096]).unwrap(), 4096);
    }
}

#[test]
fn mkdir_unlink_rename() {
    let mut m = open();
    m.mkdir(b"/sub").unwrap();
    assert_eq!(m.stat(b"/sub").unwrap().0, KIND_DIR);
    assert_eq!(m.mkdir(b"/sub").unwrap_err(), easy_svc::errno::EEXIST);
    assert_eq!(m.write_at(b"/sub/a.txt", 0, b"data").unwrap(), 4);
    assert_eq!(m.unlink(b"/sub").unwrap_err(), easy_svc::errno::ENOTEMPTY);
    m.rename(b"/sub/a.txt", b"/moved.txt").unwrap();
    assert_eq!(m.stat(b"/sub/a.txt").unwrap_err(), easy_svc::errno::ENOENT);
    let mut b = [0u8; 8];
    assert_eq!(m.read_at(b"/moved.txt", 0, &mut b).unwrap(), 4);
    assert_eq!(&b[..4], b"data");
    m.unlink(b"/moved.txt").unwrap();
    m.unlink(b"/sub").unwrap();
    assert_eq!(m.stat(b"/sub").unwrap_err(), easy_svc::errno::ENOENT);
}

#[test]
fn fs_session_over_minix() {
    let mut m = open();
    let mut s = FsSession::new();
    let mut f = frame("/hello.txt", 64);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_STAT, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(fs::decode_stat(r.value()), (KIND_FILE, 5));
    let r = unsafe { s.handle(&mut m, &req(fs::OP_SIZE, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 5);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_READ, 16, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 5);
    assert_eq!(&f[SESS_HDR..SESS_HDR + 5], b"hello");
    let mut f = frame("/hello.txt", 64);
    f[SESS_HDR..SESS_HDR + 3].copy_from_slice(b"HI!");
    let r = unsafe { s.handle(&mut m, &req(fs::OP_WRITE, 3, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 3);
    let mut b = [0u8; 8];
    assert_eq!(m.read_at(b"/hello.txt", 0, &mut b).unwrap(), 5);
    assert_eq!(&b[..5], b"HI!lo");
    // SET_ROOT /dir: "/x" becomes /dir/x
    let mut f = frame("/dir", 64);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_SET_ROOT, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 1);
    let mut f = frame("/x", 64);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_SIZE, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.errno(), easy_svc::errno::ENOENT);
    let mut f = frame("/x", 64);
    f[SESS_HDR..SESS_HDR + 4].copy_from_slice(b"root");
    let r = unsafe { s.handle(&mut m, &req(fs::OP_WRITE, 4, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 4);
    assert_eq!(m.stat(b"/dir/x").unwrap(), (KIND_FILE, 4));
    let mut f = frame("/d2", 64);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_MKDIR, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 0);
    assert_eq!(m.stat(b"/dir/d2").unwrap().0, KIND_DIR);
    let mut f = frame("/d2", 64);
    let r = unsafe { s.handle(&mut m, &req(fs::OP_UNLINK, 0, 0), f.as_mut_ptr(), f.len()) };
    assert_eq!(r.value(), 0);
    assert_eq!(m.stat(b"/dir/d2").unwrap_err(), easy_svc::errno::ENOENT);
}

#[test]
fn unlink_releases_zones_and_inodes() {
    let mut m = open();
    let free_zones = |m: &mut MinixFs<MemDev>| -> usize {
        let mut b = [0u8; 1024];
        m.dev.read_block(3, &mut b);
        let mut n = 0;
        for bit in 0..(NB - 6) { if b[bit / 8] & (1 << (bit % 8)) == 0 { n += 1; } }
        n
    };
    let z0 = free_zones(&mut m);
    let data = vec![7u8; 5000];
    m.write_at(b"/tmp.bin", 0, &data).unwrap();
    assert!(free_zones(&mut m) < z0);
    m.unlink(b"/tmp.bin").unwrap();
    assert_eq!(free_zones(&mut m), z0, "zones leaked after unlink");
    let mut b = [0u8; 1024];
    m.dev.read_block(1, &mut b);
    assert_eq!(rd16(&b, 16), 0x138F);
}


/// Optional cross-check against a real `mkfs.minix -1` image. Writes a file
/// and dumps the resulting image so `fsck.minix` can validate on-disk layout.
/// Skipped when the fixture path is absent (CI without util-linux).
#[test]
fn real_mkfs_image_roundtrip() {
    let path = "/tmp/mtest/m256.img";
    let Ok(bytes) = std::fs::read(path) else { return; };
    let nb = bytes.len() / BS;
    let mut blocks = vec![[0u8; BS]; nb];
    for (i, b) in blocks.iter_mut().enumerate() {
        b.copy_from_slice(&bytes[i * BS..(i + 1) * BS]);
    }
    let mut m = MinixFs::new(MemDev { blocks }).expect("mkfs.minix -1 image parses");
    assert_eq!(m.stat(b"/").unwrap().0, KIND_DIR);
    m.mkdir(b"/etc").unwrap();
    m.write_at(b"/etc/hosts", 0, b"127.0.0.1 localhost\n").unwrap();
    for i in 0..30 { m.write_at(std::format!("/etc/f{i}").as_bytes(), 0, b"x").unwrap(); }
    m.write_at(b"/big.bin", 0, &vec![0x5au8; 20 * 1024]).unwrap();
    let mut out = Vec::new();
    for b in &m.dev.blocks { out.extend_from_slice(b); }
    std::fs::write("/tmp/mtest/out.img", &out).unwrap();
    // re-read from the dumped image
    let mut blocks2 = vec![[0u8; BS]; nb];
    for (i, b) in blocks2.iter_mut().enumerate() { b.copy_from_slice(&out[i * BS..(i + 1) * BS]); }
    let mut m2 = MinixFs::new(MemDev { blocks: blocks2 }).unwrap();
    let mut buf = vec![0u8; 20 * 1024];
    assert_eq!(m2.read_at(b"/big.bin", 0, &mut buf).unwrap(), 20 * 1024);
    assert!(buf.iter().all(|&x| x == 0x5a));
    assert_eq!(m2.stat(b"/etc/hosts").unwrap(), (KIND_FILE, 20));
}
