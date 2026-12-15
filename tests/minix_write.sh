#!/usr/bin/env bash
# minix_write.sh — guest WRITE-path regression for minixfs. Unlike minix_regress
# (read-only: host pre-populates, guest only reads), this exercises the REAL guest
# write path over the blk driver:
#   * boot minixfs as the fs server + minixver as init,
#   * minixver writes /wtest (5000 B, direct+single-indirect) via fs_write_all
#     (dataspace WRITE_FROM), then reads it back and verifies,
#   * after QEMU exits the host reads /wtest straight off the disk image and
#     requires fsck.minix -f to be clean.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
W=/tmp/minixw
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Keep the bootstrap elfs in build/ in sync with the freshly-built target/
# (otherwise a stale driver - e.g. blk without bulk-write - runs in-guest).
TGT="$S/target/x86_64-unknown-none/release"
for b in bootinit_rs virtio_blk_rs init_rs switchctl_rs minixfs_rs netstack_rs simplefetch; do
  if [ -x "$TGT/$b" ]; then cp -f "$TGT/$b" "$U/$b.elf"; fi
done
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

# Populate the disk with just a minimal root (so there is a live dir to grow).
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
split=grab("struct SplitPath<'a>","struct MinixSrv")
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
    // leave root as-is (it has . and ..). guest will grow it.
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

for s in bootinit_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/fw_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/fw_minixfs.elf "$S/target/x86_64-unknown-none/release/minixfs_rs"
strip -s -o /tmp/fw_minixver.elf "$S/target/x86_64-unknown-none/release/minixver"
python3 ${EASY_KERNEL}/testprog/mkmanifest.py "$W/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/fw_bootinit_rs.elf:/init /tmp/fw_virtio_blk_rs.elf:/bin/blk /tmp/fw_minixfs.elf:/bin/sqfs \
  /tmp/fw_minixver.elf:/bin/init /tmp/fw_switchctl_rs.elf:/bin/switchctl "$W/manifest.bin:/etc/manifest" \
  DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 40 "rdi=25599|rdi=25482" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"

# Strict fsck gate: the guest-written disk MUST be fully clean (no i_nlinks /
# counted / bitmap warnings). fsck.minix prints fixed issues to stdout even with
# rc 0, so we fail on any such diagnostic line.
FSCK_OUT=$(fsck.minix -f "$W/disk.img" 2>&1 || true)
if echo "$FSCK_OUT" | grep -qiE "i_nlinks|counted=|bitmap|corrupt|differs|wrong|not clean"; then
  echo "FAIL: disk not fsck-clean after guest write:"; echo "$FSCK_OUT" | head; exit 1
fi
echo "fsck: clean"
python3 - "$W/disk.img" "$W/serial.log" <<'PY'
import sys, struct
img=sys.argv[1]; d=open(sys.argv[2],"rb").read().decode("latin1")
import re
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def lg(msg): return [(v>>16)&0xffff for v in vals if (v&0xffff)==(0x6300|msg)]
def fnv(b):
    h=1469598103934665603
    for x in b: h=((h^x)*1099511628211)&0xffffffffffffffff
    return h
# guest-side: did write+readback report success?
w_ok = bool(lg(0x82))
rb_h = 0
for k in range(4):
    v=lg(0x86+k)
    if v: rb_h |= v[0]<<(16*k)
exp = bytes((i*7+3)&0xff for i in range(5000))
exp_h = fnv(exp)
guest_rb = lg(0x85)  # readback length lo16
print("guest: write_ok=%s readback_len=%s readback_fnv_match=%s" % (w_ok, guest_rb, rb_h==exp_h))
# host-side: read /wtest off disk and fsck.
raw=open(img,"rb").read()
sb=raw[1024:1056]; ninodes,nzones,imap,zmap,firstdata=struct.unpack_from("<5H",sb,0)
ino_blk=2+imap+zmap
def read_file(n):
    o=ino_blk*1024+(n-1)*32; ib=raw[o:o+32]
    size=struct.unpack_from("<I",ib,4)[0]; zs=[struct.unpack_from("<H",ib,14+2*i)[0] for i in range(9)]
    out=bytearray()
    def zr(z,c): return raw[z*1024:z*1024+c] if z else b"\0"*c
    for i in range(7):
        if len(out)>=size: break
        n2=min(1024,size-len(out)); out+=zr(zs[i],n2)
    if len(out)<size and zs[7]:
        ind=raw[zs[7]*1024:zs[7]*1024+1024]
        for k in range(512):
            if len(out)>=size: break
            z=struct.unpack_from("<H",ind,k*2)[0]; n2=min(1024,size-len(out)); out+=zr(z,n2)
    return bytes(out[:size])
root=read_file(1)
ino=None
for off in range(0,len(root),32):
    e=root[off:off+32]; num=struct.unpack_from("<H",e,0)[0]; nm=e[2:].split(b"\x00")[0]
    if nm==b"wtest": ino=num
ok = w_ok and (rb_h==exp_h) and ino is not None
if ino is not None:
    got=read_file(ino)
    print(f"host disk /wtest len={len(got)} match={got==exp}")
    ok = ok and got==exp
else:
    print("host disk /wtest NOT FOUND")
print("SEQ: MINIX_WRITE_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
