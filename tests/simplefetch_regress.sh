#!/usr/bin/env bash
# simplefetch_regress.sh — end-to-end "download over TCP, save to the minixfs disk".
#   1. Boot archive (cpio): /init=bootinit, /bin/blk, /bin/sqfs=minixfs server,
#      /bin/switchctl, /etc/manifest (declares netstack + fetch by disk path).
#   2. Minix data disk: /bin/netstack, /bin/fetch (loaded by init over the running
#      minix fs). Host TCP server on 127.0.0.1:9999 sends a fixed 200000-byte
#      pattern then closes (slirp maps guest 10.0.2.2 -> host loopback).
#   3. init spawns netstack (role NET) and simplefetch (role FETCH). simplefetch
#      connects, downloads, writes /download.bin back to the SAME minix disk in one
#      dataspace transfer.
#   4. After QEMU exits: fsck.minix the disk and read /download.bin on the host,
#      asserting exact length + bytes.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=/root/easy-os-userland/build
K=/root/easy-os-kernel
W=/tmp/fetchreg
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin"
# Keep the bootstrap elfs in build/ in sync with the freshly-built target/
# (otherwise a stale driver - e.g. blk without bulk-write - runs in-guest).
TGT="$S/target/x86_64-unknown-none/release"
for b in bootinit_rs virtio_blk_rs init_rs switchctl_rs minixfs_rs netstack_rs simplefetch; do
  if [ -x "$TGT/$b" ]; then cp -f "$TGT/$b" "$U/$b.elf"; fi
done
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

N=200000
python3 - "$W/payload.bin" "$N" <<'PY'
import sys
n=int(sys.argv[2]); open(sys.argv[1],"wb").write(bytes((i*17+5)&0xff for i in range(n)))
PY

# 1) Data disk: /bin/netstack + /bin/fetch loaded by init over the minix fs.
cp "$S/target/x86_64-unknown-none/release/netstack_rs" "$W/root/bin/netstack"
cp "$S/target/x86_64-unknown-none/release/simplefetch" "$W/root/bin/fetch"
for f in "$W/root/bin/"*; do strip -s "$f" 2>/dev/null || true; done
python3 /root/easy-os-kernel/testprog/mkmanifest.py "$W/manifest.bin" \
  "name=net,path=/bin/netstack,need=0,persist=1,role=7" \
  "name=fetch,path=/bin/fetch,need=0,persist=0,role=9" >/dev/null

# Populate the minix disk with those two binaries (using the real Fs impl).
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
stat_scratch="\n".join(l for l in src.splitlines() if l.startswith("static mut WHOLE") or l.startswith("static mut DIRSCRATCH"))+"\n"
split=grab("struct SplitPath<'a>","fn read_path")
h=r'''
use std::fs::{File,read};
use std::os::unix::fs::FileExt;
use std::cell::RefCell;
thread_local!{static IMG:RefCell<Option<File>>=RefCell::new(None);}
fn img_open(p:&str){IMG.with(|c|*c.borrow_mut()=Some(File::options().read(true).write(true).open(p).unwrap()));}
fn read_bytes(o:u64,d:&mut[u8])->bool{IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.read_exact_at(d,o).is_ok()})}
fn write_bytes_at(o:u64,s:&[u8])->bool{IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.write_all_at(s,o).is_ok()})}
fn mkdir_dot(fs:&Fs, name:&[u8], parent:usize)->usize{
    let ino=fs.alloc_inode(); let mut ib=[0u8;INO_SIZE];
    wr16(&mut ib,0,0o040755); wr32(&mut ib,4,(2*DIR_ENTRY) as u32); ib[13]=2; fs.write_inode(ino,&ib);
    let mut body=[0u8;2*DIR_ENTRY]; wr16(&mut body,0,ino as u16); body[2]=b'.';
    wr16(&mut body,DIR_ENTRY,parent as u16); body[DIR_ENTRY+2]=b'.'; body[DIR_ENTRY+3]=b'.';
    fs.write_file(ino,&body); fs.dir_add(parent,name,ino); fs.bump_nlinks(parent,1); ino
}
fn put(fs:&Fs,dir:usize,name:&[u8],path:&str){
    let data=read(path).unwrap();
    let ino=fs.alloc_inode(); let mut ib=[0u8;INO_SIZE]; wr16(&mut ib,0,0o100644); ib[13]=1; fs.write_inode(ino,&ib);
    assert!(fs.write_file(ino,&data)==data.len(),"write {}",path);
    assert!(fs.dir_add(dir,name,ino),"link {}",path);
}
fn main(){
    let img=std::env::args().nth(1).unwrap(); img_open(&img);
    let fs=Fs::load().expect("load");
    let bin=mkdir_dot(&fs,b"bin",1);
    put(&fs,bin,b"netstack","/tmp/fetchreg/root/bin/netstack");
    put(&fs,bin,b"fetch","/tmp/fetchreg/root/bin/fetch");
    println!("populated minix data disk");
}
'''
out="#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+stat_scratch+impl_fs+"\n"+split+"\n"+h
open(sys.argv[2],"w").write(out)
PY
rustc -O -o "$W/pop" "$W/pop.rs" 2>"$W/pop.log" || { echo "FAIL: pop compile"; cat "$W/pop.log"; exit 1; }
dd if=/dev/zero of="$W/disk.img" bs=1M count=16 status=none
mkfs.minix -1 -n 30 "$W/disk.img" >/dev/null
"$W/pop" "$W/disk.img"
fsck.minix -f "$W/disk.img" >/dev/null 2>&1 || { echo "FAIL: populated disk not fsck-clean"; fsck.minix -f "$W/disk.img"; exit 1; }

# 2) Boot archive: bootinit + blk + minixfs(as /bin/sqfs) + switchctl + manifest.
for s in bootinit_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/ff_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/ff_minixfs.elf "$S/target/x86_64-unknown-none/release/minixfs_rs"
python3 /root/easy-os-userland/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/ff_bootinit_rs.elf:/init /tmp/ff_virtio_blk_rs.elf:/bin/blk \
  /tmp/ff_minixfs.elf:/bin/sqfs /tmp/ff_init_rs.elf:/bin/init /tmp/ff_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
cp "$W/disk.img" "$K/build/disk.img"

# Host TCP server: send the payload then close.
cat > "$W/host.py" <<PY
import socket
data=open("$W/payload.bin","rb").read()
srv=socket.socket(); srv.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
srv.bind(("127.0.0.1",9999)); srv.listen(1); srv.settimeout(140)
try:
    c,_=srv.accept(); c.sendall(data); c.close(); print("HOST sent",len(data))
except Exception as ex: print("HOST err",ex)
PY
python3 "$W/host.py" >"$W/host.log" 2>&1 &
HP=$!
pkill -9 qemu-system 2>/dev/null || true; sleep 1
timeout 90 taskset -c 0,2 qemu-system-x86_64 -machine microvm,accel=kvm -cpu host,+vmx -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$K/build/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf" > "$W/serial.log" 2>&1 || true
wait $HP 2>/dev/null || true
cat "$W/host.log"

# 3) Verify the downloaded file on the disk.
python3 - "$K/build/disk.img" "$W/payload.bin" <<'PY'
import sys, struct
img=sys.argv[1]; exp=open(sys.argv[2],"rb").read()
raw=open(img,"rb").read()
sb=raw[1024:1024+32]
ninodes,nzones,imap,zmap,firstdata=struct.unpack_from("<5H",sb,0)
ino_blk=2+imap+zmap
def read_file(n):
    o=ino_blk*1024+(n-1)*32; ib=raw[o:o+32]
    size=struct.unpack_from("<I",ib,4)[0]
    zs=[struct.unpack_from("<H",ib,14+2*i)[0] for i in range(9)]
    out=bytearray()
    def zread(z,cnt):
        return raw[z*1024:z*1024+cnt] if z else b"\0"*cnt
    for i in range(7):
        if len(out)>=size: break
        n2=min(1024,size-len(out)); out+=zread(zs[i],n2)
    if len(out)<size and zs[7]:
        ind=raw[zs[7]*1024:zs[7]*1024+1024]
        for k in range(512):
            if len(out)>=size: break
            z=struct.unpack_from("<H",ind,k*2)[0]; n2=min(1024,size-len(out)); out+=zread(z,n2)
    if len(out)<size and zs[8]:
        dind=raw[zs[8]*1024:zs[8]*1024+1024]
        for a in range(512):
            if len(out)>=size: break
            iz=struct.unpack_from("<H",dind,a*2)[0]
            if not iz: continue
            ind=raw[iz*1024:iz*1024+1024]
            for k in range(512):
                if len(out)>=size: break
                z=struct.unpack_from("<H",ind,k*2)[0]; n2=min(1024,size-len(out)); out+=zread(z,n2)
    return bytes(out[:size])
root=read_file(1)
ino=None
for off in range(0,len(root),32):
    e=root[off:off+32]; num=struct.unpack_from("<H",e,0)[0]; nm=e[2:].split(b"\0")[0]
    if nm==b"download.bin": ino=num
if ino is None:
    print("FAIL: /download.bin not found on disk"); sys.exit(1)
got=read_file(ino)
print(f"DISK /download.bin len={len(got)} match={got==exp}")
print("SEQ: SIMPLEFETCH_ALL_PASS" if got==exp else "SEQ: FAIL")
sys.exit(0 if got==exp else 1)
PY
