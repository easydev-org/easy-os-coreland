//! Host tests for the SquashFS v4 backend. Uses a real `mksquashfs` image when
//! present at /tmp/mtest/test.sqfs (built in CI/dev), plus a synthetic image
//! for compression-free metadata.
#![cfg(test)]

use super::*;
use core::prelude::v1::*;
use std::vec;
use std::vec::Vec;
use std::string::String;
use easy_svc::fs::{Lower, KIND_DIR, KIND_FILE, KIND_SYMLINK};

struct MemImg { data: Vec<u8> }
impl Image for MemImg {
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> Result<(), ()> {
        let o = off as usize;
        if o + out.len() > self.data.len() { return Err(()); }
        out.copy_from_slice(&self.data[o..o + out.len()]);
        Ok(())
    }
    fn len(&self) -> u64 { self.data.len() as u64 }
}

#[test]
fn rejects_bad_image() {
    assert!(SqfsFs::new(MemImg { data: vec![0u8; 128] }).is_none());
    assert!(SqfsFs::new(MemImg { data: vec![] }).is_none());
}

#[test]
fn real_mksquashfs_image() {
    let Ok(bytes) = std::fs::read("/tmp/mtest/test.sqfs") else { return; };
    let mut fs = SqfsFs::new(MemImg { data: bytes }).expect("valid squashfs image");
    // root directory
    assert_eq!(fs.stat(b"/").unwrap().0, KIND_DIR);
    // file, size and content
    assert_eq!(fs.stat(b"/hello.txt").unwrap(), (KIND_FILE, 11));
    let mut buf = [0u8; 32];
    let n = fs.read_at(b"/hello.txt", 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"hello world");
    // offset read
    let mut b2 = [0u8; 5];
    assert_eq!(fs.read_at(b"/hello.txt", 6, &mut b2).unwrap(), 5);
    assert_eq!(&b2, b"world");
    // subdirectory + file
    assert_eq!(fs.stat(b"/sub").unwrap().0, KIND_DIR);
    assert_eq!(fs.stat(b"/sub/a.txt").unwrap(), (KIND_FILE, 96));
    let mut a = [0u8; 128];
    let n = fs.read_at(b"/sub/a.txt", 0, &mut a).unwrap();
    assert_eq!(n, 96);
    assert!(a[..96].iter().all(|&x| x == b'A'));
    // symlink (readlink and follow)
    let mut t = [0u8; 64];
    let n = fs.readlink(b"/link", &mut t).unwrap();
    assert_eq!(&t[..n], b"hello.txt");
    assert_eq!(fs.stat(b"/link").unwrap(), (KIND_FILE, 11));
    let mut l = [0u8; 32];
    let n = fs.read_at(b"/link", 0, &mut l).unwrap();
    assert_eq!(&l[..n], b"hello world");
    // readdir
    let mut names = [0u8; 256];
    let n = fs.readdir(b"/", &mut names).unwrap();
    let mut got = Vec::new();
    let mut o = 0;
    while o < n {
        let l = names[o + 1] as usize;
        got.push(String::from_utf8(names[o + 2..o + 2 + l].to_vec()).unwrap());
        o += 2 + l;
    }
    got.sort();
    assert_eq!(got, vec!["hello.txt", "link", "sub"]);
    // missing, directory read, writes
    assert_eq!(fs.stat(b"/none").unwrap_err(), easy_svc::errno::ENOENT);
    assert_eq!(fs.read_at(b"/sub", 0, &mut buf).unwrap_err(), easy_svc::errno::EISDIR);
    assert_eq!(fs.write_at(b"/x", 0, b"y").unwrap_err(), easy_svc::errno::EROFS);
    // path normalisation: /./sub/../sub/a.txt
    assert_eq!(fs.stat(b"/./sub/../sub/a.txt").unwrap(), (KIND_FILE, 96));
}

