#!/usr/bin/env bash
# minix_regress.sh — guest regression for the minixfs server's dataspace read path.
#   1. Builds a real `mkfs.minix -1 -n 30` image and populates it with known-pattern
#      files using the server's own `Fs` logic (host harness), then fsck-checks it.
#   2. Boots minixfs AS the fs server (installed in the /bin/sqfs slot that bootinit
#      loads) and runs `minixver` as init, which reads every file back through
#      `fs_read_all` — the dataspace READ_INTO path.
#   3. Compares per-file length + 64-bit FNV-1a against the host.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
W=/tmp/minixreg
rm -rf "$W"; mkdir -p "$W"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

# Keep the bootstrap elfs in build/ in sync with the freshly-built target/
# (otherwise a stale driver - e.g. blk without bulk-write - runs in-guest).
TGT="$S/target/x86_64-unknown-none/release"
for b in bootinit_rs virtio_blk_rs init_rs switchctl_rs minixfs_rs netstack_rs simplefetch; do
  if [ -x "$TGT/$b" ]; then cp -f "$TGT/$b" "$U/$b.elf"; fi
done
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix not installed"; exit 0; }

# 1) Populate harness (extracts the real Fs impl from the server source).
python3 - "$S/minixfs_rs/src/main.rs" "$W/populate.rs" <<'PY'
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
fn mkfile(fs:&Fs, name:&[u8], data:&[u8]) {
    let ino=fs.alloc_inode(); assert!(ino!=0,"alloc");
    let mut ib=[0u8;INO_SIZE]; wr16(&mut ib,0,0o100644); ib[13]=1; fs.write_inode(ino,&ib);
    assert!(fs.write_file(ino,data)==data.len(),"write");
    assert!(fs.dir_add(1,name,ino),"link");
}
fn main(){
    let path=std::env::args().nth(1).expect("image");
    img_open(&path);
    let mut fs=Fs { sb: Sb { ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0 } }; assert!(Fs::load_into(&mut fs),"load");
    mkfile(&fs,b"small",b"hello\n");
    let mut v=vec![0u8;3000];    for i in 0..v.len(){v[i]=(i*5+1) as u8;}  mkfile(&fs,b"frag",&v);
    let mut v=vec![0u8;7168];    for i in 0..v.len(){v[i]=(i*7+3) as u8;}  mkfile(&fs,b"direct7k",&v);
    let mut v=vec![0u8;65536];   for i in 0..v.len(){v[i]=(i*11+7) as u8;} mkfile(&fs,b"multi",&v);
    let mut v=vec![0u8;400000];  for i in 0..v.len(){v[i]=(i*13+2) as u8;} mkfile(&fs,b"big",&v);
    println!("populated image");
}
'''
out="#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+stat_scratch+impl_fs+"\n"+splitpath+"\n"+harness
open(sys.argv[2],"w").write(out)
PY
rustc -O -o "$W/populate" "$W/populate.rs" 2>"$W/populate.log" || { echo "FAIL: populate compile"; cat "$W/populate.log"; exit 1; }
dd if=/dev/zero of="$W/disk.img" bs=1M count=8 status=none
mkfs.minix -1 -n 30 "$W/disk.img" >/dev/null
"$W/populate" "$W/disk.img"
fsck.minix -f "$W/disk.img" >/dev/null 2>&1 || { echo "FAIL: populated image not fsck-clean"; exit 1; }

# 2) Boot archive: minixfs in the fs-server slot (/bin/sqfs), minixver as init.
for s in bootinit_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/fm_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/fm_minixfs.elf "$S/target/x86_64-unknown-none/release/minixfs_rs"
strip -s -o /tmp/fm_minixver.elf "$S/target/x86_64-unknown-none/release/minixver"
python3 ${EASY_KERNEL}/testprog/mkmanifest.py "$W/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/fm_bootinit_rs.elf:/init /tmp/fm_virtio_blk_rs.elf:/bin/blk /tmp/fm_minixfs.elf:/bin/sqfs \
  /tmp/fm_minixver.elf:/bin/init /tmp/fm_switchctl_rs.elf:/bin/switchctl "$W/manifest.bin:/etc/manifest" \
  DIR:/bin DIR:/etc >/dev/null 2>&1

pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 45 "rdi=25599|rdi=25482" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"

# 3) Compare guest FNV/len against the host.
python3 - "$W/serial.log" <<'PY'
import re, sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def lg(msg):
    return [(v>>16)&0xffff for v in vals if (v&0xffff)==(0x6300|msg)]
def fnv(b):
    h=1469598103934665603
    for x in b: h=((h^x)*1099511628211)&0xffffffffffffffff
    return h
files=[b"/small", b"/frag", b"/direct7k", b"/multi", b"/big"]
pats=[b"hello\n",
      bytes((i*5+1)&0xff for i in range(3000)),
      bytes((i*7+3)&0xff for i in range(7168)),
      bytes((i*11+7)&0xff for i in range(65536)),
      bytes((i*13+2)&0xff for i in range(400000))]
ok = bool(lg(0xFF))
if not ok: print("FAIL: minixver did not finish")
for i,f in enumerate(files):
    exp_len=len(pats[i]); exp_fnv=fnv(pats[i])
    lo=lg(0x20+2*i); hi=lg(0x21+2*i)
    glen=(lo[0] if lo else 0) | ((hi[0] if hi else 0)<<16)
    w=[lg(0x40+4*i+k) for k in range(4)]
    gfnv=0
    for k in range(4):
        if w[k]: gfnv |= w[k][0]<<(16*k)
    good = (glen==exp_len and gfnv==exp_fnv)
    if not good: ok=False
    print(f"  {f.decode():10s} guest len={glen} fnv={gfnv:#x} | host len={exp_len} fnv={exp_fnv:#x}  {'OK' if good else 'MISMATCH'}")
print("SEQ: MINIX_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
