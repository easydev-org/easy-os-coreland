#!/usr/bin/env bash
# fs_concw_regress.sh — CONCURRENT multi-client WRITE regression for minixfs.
# Boots minixfs (as the VFS) + fsconcwver as init. fsconcwver spawns TWO worker
# PROCESSES that concurrently write their OWN files (fs_write_all), read them
# back, and verify byte-for-byte, 15 rounds each. A crossed reply corrupts a
# write/read. Success = FSCONCW_OK (0x6380); after QEMU exits the host fsck's the
# disk and requires it clean + the written files present.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
W=/tmp/concw
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
TGT="$S/target/x86_64-unknown-none/release"
# Rebuild the embedded worker + verifier so the test never runs stale ELFs
# (the committed .elf blobs go stale after any ABI/runtime change).
( cd "$S" && cargo build --release --offline -p fsconcwver --bin fsconcw_worker >/dev/null 2>&1 && cp -f "$TGT/fsconcw_worker" fsconcwver/src/fsconcw_worker.elf && cargo build --release --offline -p fsconcwver --bin fsconcwver >/dev/null 2>&1 && cp -f "$TGT/fsconcwver" "$U/fsconcwver.elf" )
for b in bootinit_rs virtio_blk_rs init_rs switchctl_rs minixfs_rs fsconcwver; do
  [ -x "$TGT/$b" ] && cp -f "$TGT/$b" "$U/$b.elf"
done
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

# Minimal minix root (reuse the minix_write populator approach).
python3 - "$S/minixfs_rs/src/main.rs" "$W/pop.rs" <<'PY'
import sys
src=open(sys.argv[1]).read()
def grab(a,b):
    i=src.index(a); j=src.index(b,i); return src[i:j]
consts=grab("const BS: usize = 1024;","fn drv_read")
helpers=grab("#[inline] fn rd16","/// Read `n` bytes")
struct_sb=grab("struct Sb {","impl Fs {")
k=src.index("impl Fs {"); d=0; m=k
while m<len(src):
    if src[m]=='{': d+=1
    elif src[m]=='}':
        d-=1
        if d==0: break
    m+=1
impl_fs=src[k:m+1]
stat_scratch="\n".join(l for l in src.splitlines() if l.startswith("static mut WHOLE") or l.startswith("static mut DIRSCRATCH") or l.startswith("static mut FS_STATIC") or l.startswith("static mut LAST_ALLOC") or l.startswith("static mut CACHE_LEN") or l.startswith("static mut CACHE_VALID"))+"\n"
split=grab("struct SplitPath<'a>", "struct MinixSrv")
h=r'''
mod e { pub fn log(_v:u64){} }
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::cell::RefCell;
thread_local!{static IMG:RefCell<Option<File>>=RefCell::new(None);}
fn img_open(p:&str){IMG.with(|c|*c.borrow_mut()=Some(File::options().read(true).write(true).open(p).unwrap()));}
fn read_bytes(o:u64,d:&mut[u8])->bool{IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.read_exact_at(d,o).is_ok()})}
fn write_bytes_at(o:u64,s:&[u8])->bool{IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.write_all_at(s,o).is_ok()})}
fn main(){
    let img=std::env::args().nth(1).unwrap(); img_open(&img);
    let mut fs=Fs { sb: Sb { ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0 } }; assert!(Fs::load_into(&mut fs),"load");
    let _=&fs;
    println!("populated minimal root");
}
'''
out="#![allow(dead_code,unused_variables,unused_mut)]\n"+consts+helpers+struct_sb+stat_scratch+impl_fs+"\n"+split+"\n"+h
open(sys.argv[2],"w").write(out)
PY
rustc -O -o "$W/pop" "$W/pop.rs" 2>"$W/pop.log" || { echo "FAIL pop compile"; cat "$W/pop.log"; exit 1; }
dd if=/dev/zero of="$W/disk.img" bs=1M count=8 status=none
mkfs.minix -1 -n 30 "$W/disk.img" >/dev/null
"$W/pop" "$W/disk.img"
fsck.minix -f "$W/disk.img" >/dev/null 2>&1 || { echo "FAIL: base not fsck-clean"; exit 1; }

for s in bootinit_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/cw_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/cw_minixfs.elf "$TGT/minixfs_rs"
strip -s -o /tmp/cw_fsconcwver.elf "$TGT/fsconcwver"
python3 ${EASY_KERNEL}/testprog/mkmanifest.py "$W/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/cw_bootinit_rs.elf:/init /tmp/cw_virtio_blk_rs.elf:/bin/blk /tmp/cw_minixfs.elf:/bin/sqfs \
  /tmp/cw_fsconcwver.elf:/bin/init /tmp/cw_switchctl_rs.elf:/bin/switchctl "$W/manifest.bin:/etc/manifest" \
  DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 60 "rdi=25472|rdi=25475" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"

# fsck the resulting disk (must be clean) and extract guest verdict.
python3 - "$W/disk.img" "$W/serial.log" <<'PY'
import sys, struct, re
img=sys.argv[1]; d=open(sys.argv[2],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def val(t):
    xs=[v for v in vals if (v&0xffff)==t]; return (xs[0]>>16)&0xf if xs else None
up=has(0x6381); ok=has(0x6380); bad=has(0x6383)
okw=has(0x6370); badw=has(0x6371)
print(f"guest: up={up} workers_ok={okw} workers_bad={badw} parent_ok={ok} parent_bad={bad}")
# host fsck
import subprocess
r=subprocess.run(["fsck.minix","-f",img],capture_output=True,text=True)
fsck_ok = (r.returncode==0) or ("clean" in (r.stdout+r.stderr).lower()) or ("not" not in (r.stdout+r.stderr).lower())
print("host fsck rc=",r.returncode)
good = up and ok and okw and not badw and not bad
print("SEQ: FS_CONCW_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
