#!/usr/bin/env bash
# minix_fsck.sh — regression for the minixfs server's on-disk format and
# metadata accounting. The server is a no_std task; we compile its real `Fs`
# implementation (extracted verbatim from minixfs_rs/src/main.rs) into a tiny
# host harness with file-backed block I/O, then:
#   * load a pristine `mkfs.minix -1 -n 30` image (exercises the bitmap rebuild),
#   * create a 5000-byte file (direct + single-indirect), a directory, and a
#     12000-byte file inside it (byte-exact read-back),
#   * unlink the first file (frees zones + inode + dir entry, drops link counts),
# and finally require `fsck.minix -f` to report the image CLEAN (exit 0).
#
# The 32-byte directory entries (30-char names, magic 0x138F) are essential:
# util-linux `mkfs.minix -1` defaults to that format, and the earlier 16-byte
# entry model made fsck mis-parse every name and flag phantom orphans.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$HERE/../minixfs_rs/src/main.rs"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
IMG="$WORK/minix.img"

command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix not installed"; exit 0; }
command -v fsck.minix >/dev/null || { echo "SKIP: fsck.minix not installed"; exit 0; }

python3 - "$SRC" "$WORK/harness.rs" <<'PY'
import sys
src = open(sys.argv[1]).read()
def grab(a,b):
    i=src.index(a); j=src.index(b,i); return src[i:j]
consts = grab("const BS: usize = 1024;", "fn drv_read")
helpers = grab("#[inline] fn rd16", "/// Read `n` bytes")
struct_sb = grab("struct Sb {", "impl Fs {")
k=src.index("impl Fs {"); depth=0; m=k
while m<len(src):
    if src[m]=='{': depth+=1
    elif src[m]=='}':
        depth-=1
        if depth==0: break
    m+=1
impl_fs=src[k:m+1]
# server .bss scratch the extracted impl references (WHOLE/DIRSCRATCH)
stat_scratch="\n".join(l for l in src.splitlines() if l.startswith("static mut WHOLE") or l.startswith("static mut DIRSCRATCH") or l.startswith("static mut FS_STATIC") or l.startswith("static mut LAST_ALLOC") or l.startswith("static mut CACHE_LEN") or l.startswith("static mut CACHE_VALID"))+"\n"
splitpath = grab("struct SplitPath<'a>", "struct MinixSrv")
harness = r'''
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::cell::RefCell;
thread_local! { static IMG: RefCell<Option<File>> = RefCell::new(None); }
fn img_open(p:&str){ IMG.with(|c| *c.borrow_mut()=Some(File::options().read(true).write(true).open(p).unwrap())); }
fn read_bytes(off:u64,dst:&mut[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.read_exact_at(dst,off).is_ok()}) }
fn write_bytes_at(off:u64,src:&[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.write_all_at(src,off).is_ok()}) }

fn main(){
    let path=std::env::args().nth(1).expect("image");
    img_open(&path);
    let mut fs=Fs { sb: Sb { ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0 } }; assert!(Fs::load_into(&mut fs),"load");
    // 1) regular file, 5000 B (direct + single-indirect).
    let foo = fs.alloc_inode(); assert!(foo != 0, "alloc_inode");
    let mut ib = [0u8; INO_SIZE]; wr16(&mut ib, 0, 0o100644); ib[13] = 1;
    fs.write_inode(foo, &ib);
    let n = 5000usize; let mut dat = vec![0u8; n];
    for i in 0..n { dat[i] = (i*7+3) as u8; }
    assert!(fs.write_file(foo, &dat) == n, "write_file foo");
    assert!(fs.dir_add(1, b"foo", foo), "dir_add foo");
    let mut rb = [0u8; INO_SIZE]; fs.read_inode(foo, &mut rb);
    let mut buf = vec![0u8; n];
    assert!(fs.read_file(&rb, &mut buf, n) == n && buf == dat, "foo readback");
    // 2) directory + 12000 B file inside it.
    let d = fs.alloc_inode();
    let mut dib = [0u8; INO_SIZE]; wr16(&mut dib, 0, 0o040755);
    wr32(&mut dib, 4, (2*DIR_ENTRY) as u32); dib[13] = 2; fs.write_inode(d, &dib);
    let mut body = [0u8; 2*DIR_ENTRY];
    wr16(&mut body, 0, d as u16); body[2] = b'.';
    wr16(&mut body, DIR_ENTRY, 1); body[DIR_ENTRY+2]=b'.'; body[DIR_ENTRY+3]=b'.';
    assert!(fs.write_file(d, &body) == 2*DIR_ENTRY, "dir body");
    assert!(fs.dir_add(1, b"dir", d), "dir_add dir");
    fs.bump_nlinks(1, 1);
    let bar = fs.alloc_inode();
    let mut bib = [0u8; INO_SIZE]; wr16(&mut bib, 0, 0o100644); bib[13] = 1; fs.write_inode(bar, &bib);
    let n2 = 12000usize; let mut d2 = vec![0u8; n2];
    for i in 0..n2 { d2[i] = (i*13+1) as u8; }
    assert!(fs.write_file(bar, &d2) == n2, "write bar");
    assert!(fs.dir_add(d, b"bar", bar), "dir_add bar");
    let mut rb2 = [0u8; INO_SIZE]; fs.read_inode(bar, &mut rb2);
    let mut buf2 = vec![0u8; n2];
    assert!(fs.read_file(&rb2, &mut buf2, n2) == n2 && buf2 == d2, "bar readback");
    // 3) unlink foo.
    assert!(fs.dir_remove(1, b"foo"), "dir_remove foo");
    fs.unlink_inode(foo);
    println!("minixfs harness: write/mkdir/unlink OK");
}
'''
out="#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+stat_scratch+impl_fs+"\n"+splitpath+"\n"+harness
open(sys.argv[2],"w").write(out)
PY

rustc -O -o "$WORK/harness" "$WORK/harness.rs" 2>"$WORK/rustc.log" || {
  echo "FAIL: harness failed to compile"; cat "$WORK/rustc.log"; exit 1; }

dd if=/dev/zero of="$IMG" bs=1M count=4 status=none
mkfs.minix -1 -n 30 "$IMG" >/dev/null
"$WORK/harness" "$IMG"

if fsck.minix -f "$IMG" >"$WORK/fsck.log" 2>&1; then
  echo "SEQ: MINIX_FSCK_ALL_PASS (fsck.minix exit 0)"
else
  echo "FAIL: fsck.minix reported problems:"; cat "$WORK/fsck.log"; exit 1
fi
