#!/usr/bin/env bash
# simplefetch_regress.sh — REAL public fetch end-to-end:
#   * host resolves example.org's IPv4 and writes "/fetch.cfg" (IP:PORT + Host)
#     into the minix data disk,
#   * boot minixfs (as the VFS) + netstack + simplefetch (role FETCH),
#   * simplefetch opens a TCP connection to example.org:80 (via slirp NAT), sends
#     "GET / HTTP/1.0", strips the response headers, and writes the BODY to
#     /download.html on the minixfs disk,
#   * host reads /download.html off the disk and checks it is the real example.org
#     page (contains "<!doctype html" / "example").
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
W=/tmp/fetchreg
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin"

# Resolve example.org IPv4 (fail the test if the pod itself has no public net).
IP=$(python3 -c 'import socket;print(socket.getaddrinfo("example.org",80,socket.AF_INET)[0][4][0])')
echo "example.org IPv4 = $IP"
# fetch.cfg: line1 "IP:PORT", line2 Host.
printf '%s:80\nexample.org\n' "$IP" > "$W/fetch.cfg"

# 1) Data disk: /bin/netstack + /bin/fetch + /fetch.cfg (loaded by init over the fs).
cp "$S/target/x86_64-unknown-none/release/netstack_rs" "$W/root/bin/netstack"
cp "$S/target/x86_64-unknown-none/release/simplefetch" "$W/root/bin/fetch"
for f in "$W/root/bin/"*; do strip -s "$f" 2>/dev/null || true; done
python3 ${EASY_KERNEL}/testprog/mkmanifest.py "$W/manifest.bin" \
  "name=net,path=/bin/netstack,need=0,persist=1,preset=net" \
  "name=fetch,path=/bin/fetch,need=0,persist=0,preset=fetch" >/dev/null

# Populate the minix disk with the two binaries + /fetch.cfg (via the real Fs impl).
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
split=grab("struct SplitPath<'a>", "struct MinixSrv")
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
    let mut fs=Fs { sb: Sb { ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0 } }; assert!(Fs::load_into(&mut fs),"load");
    let bin=mkdir_dot(&fs,b"bin",1);
    put(&fs,bin,b"netstack","/tmp/fetchreg/root/bin/netstack");
    put(&fs,bin,b"fetch","/tmp/fetchreg/root/bin/fetch");
    put(&fs,1,b"fetch.cfg","/tmp/fetchreg/fetch.cfg");
    println!("populated minix data disk + fetch.cfg");
}
'''
out="#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+stat_scratch+impl_fs+"\n"+split+"\n"+h
open(sys.argv[2],"w").write(out)
PY
rustc -O -o "$W/pop" "$W/pop.rs" 2>"$W/pop.log" || { echo "FAIL: pop compile"; cat "$W/pop.log"; exit 1; }
dd if=/dev/zero of="$W/disk.img" bs=1M count=16 status=none
mkfs.minix -1 -n 30 "$W/disk.img" >/dev/null
"$W/pop" "$W/disk.img"
cp "$W/disk.img" "$W/disk_pre.img"
fsck.minix -f "$W/disk.img" >/dev/null 2>&1 || { echo "FAIL: populated disk not fsck-clean"; exit 1; }

for s in bootinit_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/ff_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/ff_minixfs.elf "$S/target/x86_64-unknown-none/release/minixfs_rs"
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/ff_bootinit_rs.elf:/init /tmp/ff_virtio_blk_rs.elf:/bin/blk \
  /tmp/ff_minixfs.elf:/bin/sqfs /tmp/ff_init_rs.elf:/bin/init /tmp/ff_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1

# Reference: what does example.org actually return right now (body only)?
python3 - "$IP" "$W/ref.html" <<'PY'
import socket,sys
ip=sys.argv[1]; s=socket.create_connection((ip,80),timeout=10)
s.sendall(b"GET / HTTP/1.0\r\nHost: example.org\r\nConnection: close\r\n\r\n")
d=b""
while True:
    x=s.recv(4096)
    if not x: break
    d+=x
i=d.find(b"\r\n\r\n"); open(sys.argv[2],"wb").write(d[i+4:] if i>=0 else d)
print("HOST ref body bytes:", len(d)-i-4 if i>=0 else len(d))
PY

pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 120 "rdi=29183" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"

# 3) Verify: read /download.html off the disk, assert it's the real example.org page.
python3 - "$W/disk.img" <<'PY'
import sys, struct
img=sys.argv[1]; raw=open(img,"rb").read()
sb=raw[1024:1056]; ninodes,nzones,imap,zmap,firstdata=struct.unpack_from("<5H",sb,0)
ino_blk=2+imap+zmap
def read_file(n):
    o=ino_blk*1024+(n-1)*32; ib=raw[o:o+32]
    size=struct.unpack_from("<I",ib,4)[0]
    zs=[struct.unpack_from("<H",ib,14+2*i)[0] for i in range(9)]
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
    if len(out)<size and zs[8]:
        dind=raw[zs[8]*1024:zs[8]*1024+1024]
        for a in range(512):
            if len(out)>=size: break
            iz=struct.unpack_from("<H",dind,a*2)[0]
            if not iz: continue
            ind=raw[iz*1024:iz*1024+1024]
            for k in range(512):
                if len(out)>=size: break
                z=struct.unpack_from("<H",ind,k*2)[0]; n2=min(1024,size-len(out)); out+=zr(z,n2)
    return bytes(out[:size])
root=read_file(1)
ino=None
for off in range(0,len(root),32):
    e=root[off:off+32]; num=struct.unpack_from("<H",e,0)[0]; nm=e[2:].split(b"\x00")[0]
    if nm==b"download.html": ino=num
if ino is None:
    print("FAIL: /download.html not found on disk"); sys.exit(1)
body=read_file(ino).lower()
print("DISK /download.html len=%d" % len(body))
ok = (b"<!doctype html" in body or b"<html" in body) and b"example" in body
print("looks like the example.org page:", ok)
print("SEQ: SIMPLEFETCH_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
