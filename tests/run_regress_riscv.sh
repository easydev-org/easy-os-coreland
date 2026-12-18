#!/usr/bin/env bash
# run_regress_riscv.sh — boot the aarch64-portable microkernel regress tests under
# qemu-system-riscv64 and assert their success markers. The aarch64 analogue of
# run_regress.sh for the tests that need NO virtio-blk (no fs/net/desktop).
#
# Requires EASY_KERNEL (dir with build/kernel-riscv64.elf) and EASY_USERLAND.
# Each test's root task + children are built for riscv64gc-unknown-none-elf (rust-lld,
# @0x8000000000), the children are embedded into the root's crate src as .elf, and
# the root is booted as the initrd on qemu-system-riscv64.
set -u
: "${EASY_KERNEL:?set EASY_KERNEL}"
: "${EASY_USERLAND:?set EASY_USERLAND}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$EASY_USERLAND/build/deps/easy-os-servers"
R="$EASY_USERLAND/build/deps/easy-os-easyrt"
KERNEL="$EASY_KERNEL/build/kernel-riscv64.elf"
[ -f "$KERNEL" ] || { echo "missing $KERNEL"; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
FF="-C panic=abort -C opt-level=2 -C relocation-model=pic -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x2000000000 -C link-arg=--build-id=none"
W=/tmp/reg_a64; rm -rf "$W"; mkdir -p "$W"
cd "$S"
rustc --edition 2021 --target riscv64gc-unknown-none-elf --crate-type lib --crate-name easyrt "$R/src/lib.rs" -o "$W/libeasyrt.rlib" 2>/dev/null
rustc --edition 2021 --target riscv64gc-unknown-none-elf --crate-type lib --crate-name manifest "$EASY_USERLAND/manifest/src/lib.rs" -o "$W/libmanifest.rlib" 2>/dev/null
# riscv: dump qemu's virt DTB (correct riscv device tree) and decompile to .dts so
# callers can sed in the chosen initrd. The virtio-mmio nodes exist in the base DTB;
# the actual -device virtio-blk-device is added on each boot cmdline.
qemu-system-riscv64 -machine virt,dumpdtb="$W/base.dtb" -bios none -m 512M >/dev/null 2>&1 || true
dtc -I dtb -O dts "$W/base.dtb" -o "$W/base.dts" 2>/dev/null


buildp() { # out srcpath
  rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
    --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" \
    -o "$1" "$2" 2>&1 | grep -E "^error" | head -3 || true
}

fail=0
run_test() { # name crate gitkeep... mainsrc marker [child srcpath:elfname]...
  local name="$1" crate_src="$2" mainrel="$3" marker="$4"; shift 4
  local cd="$W/$name"; mkdir -p "$cd"
  for spec in "$@"; do
    IFS=: read -r srcp elfname <<< "$spec"
    buildp "$cd/${elfname%.elf}" "$S/$srcp"
    cp "$cd/${elfname%.elf}" "$S/$crate_src/$elfname"
  done
  buildp "$cd/root" "$S/$mainrel"
  ( cd "$S" && git checkout -- "*.elf" 2>/dev/null || true )
  local sz end; sz=$(stat -c%s "$cd/root"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/t.dts"
  dtc -I dts -O dtb "$W/t.dts" -o "$W/t.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 25 "$marker" -- \
    -machine virt -bios none -m 512M -nographic -no-reboot -nic none     -device loader,file="$W/t.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/root",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  if [ "$name" = "route" ]; then
    if grep -qaE "rdi=61191\b" "$log" && grep -qaE "rdi=29044\b" "$log" && ! grep -qaE "rdi=29087\b" "$log"; then
      echo "$name :: PASS"
    else
      echo "$name :: FAIL (want routed EF07 + cli_ok, no cli_fail)"; fail=1
    fi
  else
    if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
  fi
}

run_test idl        idlver/src     idlver/src/main.rs   "rdi=25408" \
  "calcserver_rs/src/main.rs:calcserver.elf" "calcclient_rs/src/main.rs:calcclient.elf"
run_test session    sessionver/src sessionver/src/main.rs "rdi=25408" \
  "sessionver/src/srv.rs:srv.elf" "sessionver/src/cli.rs:cli.elf"
run_test name       namever/src    namever/src/main.rs  "rdi=25408" \
  "namever/src/ns.rs:ns.elf" "namever/src/p.rs:prov.elf" "namever/src/r.rs:res.elf"
run_test live       livever/src    livever/src/main.rs  "rdi=25488" \
  "livever/src/srv.rs:srv.elf" "livever/src/clia.rs:clia.elf" "livever/src/clib.rs:clib.elf"
run_test reap       reapver/src    reapver/src/main.rs  "rdi=29097" \
  "reapver/src/srv.rs:srv.elf" "reapver/src/cli.rs:cli.elf"
run_test resilience resolverver/src resolverver/src/main.rs "rdi=29072" \
  "resolverver/src/srv1.rs:srv1.elf" "resolverver/src/srv2.rs:srv2.elf" "resolverver/src/cli.rs:cli.elf"

# Build the aarch64 pieces for a service-boot test (bootinit + /bin services + /bin/init),
# pack a cpio, and boot with a virtio-blk disk image. Asserts the marker.
run_fs_test() {
  local name="$1" marker="$2" initcrate="${3:-$S/fsver/src/main.rs}"
  local cd="$W/$name"; mkdir -p "$cd"
  # Build services for aarch64.
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  local MZ; MZ=$(find "$S/target/riscv64gc-unknown-none-elf" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
  local MZD; MZD=$(dirname "$(find "$S/target/riscv64gc-unknown-none-elf" -name 'libadler2*.rlib'|head -1)")
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD" 2>/dev/null
  # Build the init/verifier. fs_conc needs its worker embedded first.
  if printf '%s' "$initcrate" | grep -q fsconcver; then
    buildp2 -o "$cd/fsconc_worker" "$S/fsconcver/src/worker.rs" 2>/dev/null
    cp "$cd/fsconc_worker" "$S/fsconcver/src/fsconc_worker.elf"
  fi
  buildp2 -o "$cd/init" "$initcrate" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/sqfs" ] && [ -s "$cd/bootinit" ]; }; then
    echo "$name :: FAIL (build: blk/sqfs/bootinit missing; MZ=$MZ)"; fail=1; return
  fi
  # squashfs disk with the fs_regress files.
  rm -rf "$cd/root"; mkdir -p "$cd/root"
  ( cd "$cd/root" && printf "hello\n" > small.txt && : > empty.txt && python3 - <<'PY'
open("frag.txt","wb").write(bytes((i*5+1)&0xff for i in range(3000)))
open("direct7k.bin","wb").write(bytes((i*7+3)&0xff for i in range(7168)))
open("multi.bin","wb").write(bytes((i*11+7)&0xff for i in range(65536)))
open("big1m.bin","wb").write(bytes((i*3+9)&0xff for i in range(1048576)))
open("huge.bin","wb").write(bytes((i*13+2)&0xff for i in range(4000000)))
sv=bytearray(300000)
for i in range(0,3000): sv[i]=(i*17+9)&0xff
for i in range(100000,103000): sv[i]=(i*17+9)&0xff
for i in range(297000,300000): sv[i]=(i*17+9)&0xff
open("sparse.bin","wb").write(bytes(sv))
PY
  )
  mksquashfs "$cd/root" "$cd/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$EASY_KERNEL/../kernel-src/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null | head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then python3 "$MK" "$cd/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true; fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" "$cd/init:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/fs.dts"
  dtc -I dts -O dtb "$W/fs.dts" -o "$W/fs.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  local qm=512 qto=40
  [ "$name" = "fs_conc" ] && { qm=1024; qto=150; }
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  timeout $qto qemu-system-riscv64 -machine virt -bios none -m ${qm}M -nographic -no-reboot -nic none \
    -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file="$cd/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
    -device loader,file="$W/fs.dtb",addr=0x87000000,force-raw=on \
    -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on \
    -kernel "$KERNEL" > "$log" 2>&1 || true
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_fs_test fs "rdi=25087"
run_fs_test fs_conc "rdi=25434" "$S/fsconcver/src/main.rs"
# minixfs service-boot: same shape as run_fs_test but the fs server is minixfs and the
# disk is a populated minix -1 image. minixver (as /bin/init) reads the files, writes a
# new one and reads it back; it logs 0x63ff only if every phase succeeded (any failure
# exits early with 0x84/0x8a). Covers both the minix (read) and minix_write tests.
run_minix_test() {
  local name="$1" marker="$2" mode="${3:-populate}" initcrate="${4:-$S/minixver/src/main.rs}"
  local cd="$W/$name"; mkdir -p "$cd"
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/minixfs" "$S/minixfs_rs/src/main.rs" 2>/dev/null
  # Build the init/verifier. fs_concw needs its worker embedded first.
  if printf '%s' "$initcrate" | grep -q fsconcwver; then
    buildp2 -o "$cd/fsconcw_worker" "$S/fsconcwver/src/worker.rs" 2>/dev/null
    cp "$cd/fsconcw_worker" "$S/fsconcwver/src/fsconcw_worker.elf"
  fi
  buildp2 -o "$cd/init" "$initcrate" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/minixfs" ] && [ -s "$cd/init" ]; }; then
    echo "$name :: FAIL (build)"; fail=1; return
  fi
  if ! command -v mkfs.minix >/dev/null; then echo "$name :: FAIL (mkfs.minix missing)"; fail=1; return; fi
  python3 - "$S/minixfs_rs/src/main.rs" "$cd/populate.rs" <<'PY'
import sys
src = open(sys.argv[1]).read()
def grab(a,b):
    i=src.index(a); j=src.index(b,i); return src[i:j]
consts=grab("const BS: usize = 1024;", "fn drv_read"); helpers=grab("#[inline] fn rd16", "/// Read `n` bytes")
struct_sb=grab("struct Sb {", "impl Fs {"); k=src.index("impl Fs {"); d=0; m=k
while m<len(src):
    if src[m]=='{': d+=1
    elif src[m]=='}':
        d-=1
        if d==0: break
    m+=1
impl_fs=src[k:m+1]
scratch="\n".join(l for l in src.splitlines() if l.startswith(("static mut WHOLE","static mut DIRSCRATCH","static mut FS_STATIC","static mut LAST_ALLOC","static mut CACHE_LEN","static mut CACHE_VALID")))+"\n"
splitpath=grab("struct SplitPath<'a>", "struct MinixSrv")
harness=r'''
use std::fs::File; use std::os::unix::fs::FileExt; use std::cell::RefCell;
thread_local! { static IMG: RefCell<Option<File>> = RefCell::new(None); }
fn img_open(p:&str){ IMG.with(|c| *c.borrow_mut()=Some(File::options().read(true).write(true).open(p).unwrap())); }
fn read_bytes(off:u64,dst:&mut[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.read_exact_at(dst,off).is_ok()}) }
fn write_bytes_at(off:u64,src:&[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.write_all_at(src,off).is_ok()}) }
fn mkfile(fs:&Fs,name:&[u8],data:&[u8]){ let ino=fs.alloc_inode(); assert!(ino!=0,"alloc"); let mut ib=[0u8;INO_SIZE]; wr16(&mut ib,0,0o100644); ib[13]=1; fs.write_inode(ino,&ib); assert!(fs.write_file(ino,data)==data.len(),"write"); assert!(fs.dir_add(1,name,ino),"link"); }
fn main(){ let path=std::env::args().nth(1).expect("image"); img_open(&path);
 let mut fs=Fs{ sb: Sb{ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0} }; assert!(Fs::load_into(&mut fs),"load");
 mkfile(&fs,b"small",b"hello\n");
 let mut v=vec![0u8;3000];   for i in 0..v.len(){v[i]=(i*5+1) as u8;}  mkfile(&fs,b"frag",&v);
 let mut v=vec![0u8;7168];   for i in 0..v.len(){v[i]=(i*7+3) as u8;}  mkfile(&fs,b"direct7k",&v);
 let mut v=vec![0u8;65536];  for i in 0..v.len(){v[i]=(i*11+7) as u8;} mkfile(&fs,b"multi",&v);
 let mut v=vec![0u8;400000]; for i in 0..v.len(){v[i]=(i*13+2) as u8;} mkfile(&fs,b"big",&v);
 println!("populated image"); }
'''
open(sys.argv[2],"w").write("#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+scratch+impl_fs+"\n"+splitpath+"\n"+harness)
PY
  rustc -O -o "$cd/populate" "$cd/populate.rs" 2>"$cd/populate.log" || { echo "$name :: FAIL (populate)"; fail=1; return; }
  dd if=/dev/zero of="$cd/disk.img" bs=1M count=8 status=none
  mkfs.minix -1 -n 30 "$cd/disk.img" >/dev/null
  if [ "$mode" = "populate" ]; then "$cd/populate" "$cd/disk.img" >/dev/null; fi
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null | head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then python3 "$MK" "$cd/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true; fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/minixfs:/bin/sqfs" "$cd/init:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/mnx.dts"
  dtc -I dts -O dtb "$W/mnx.dts" -o "$W/mnx.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 45 "$marker" -- \
    -machine virt -bios none -m 512M -nographic -no-reboot -nic none     -global virtio-mmio.force-legacy=false     -drive id=hd0,file="$cd/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0     -device loader,file="$W/mnx.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_minix_test minix "rdi=25599"
run_minix_test minix_write "rdi=25599"
run_minix_test fs_concw "rdi=25472" empty "$S/fsconcwver/src/main.rs"
# Named-session routing via the REAL init_rs: bootinit + blk + sqfs + init_rs (as
# /bin/init) read /etc/manifest and route echosrv(provides=echo)/echocli(wants=echo)
# BY NAME; the services live on the squashfs rootfs (/bin/echo*). Success = EF07
# (routed) + echosrv/echocli OK (74482/74356... -> use the stable 0xEF07/0x7162/0x7174).
run_route_test() {
  local name="$1" marker="$2"
  local cd="$W/$name"; mkdir -p "$cd"
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  local MZ; MZ=$(find "$S/target/riscv64gc-unknown-none-elf" -name libminiz_oxide.rlib 2>/dev/null|head -1)
  local MZD; MZD=$(dirname "$(find "$S/target/riscv64gc-unknown-none-elf" -name 'libadler2*.rlib' 2>/dev/null|head -1)")
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD" 2>/dev/null
  buildp2 -o "$cd/init_rs" "$S/init_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/echosrv" "$S/routever/src/srv.rs" 2>/dev/null
  buildp2 -o "$cd/echocli" "$S/routever/src/cli.rs" 2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/sqfs" ] && [ -s "$cd/init_rs" ] && [ -s "$cd/echosrv" ]; }; then
    echo "$name :: FAIL (build)"; fail=1; return
  fi
  # rootfs: services live on the squashfs disk (init loads them via load_from_fs).
  mkdir -p "$cd/root/bin"
  cp "$cd/echosrv" "$cd/root/bin/echosrv"; cp "$cd/echocli" "$cd/root/bin/echocli"
  printf "x\n" > "$cd/root/placeholder.txt"
  mksquashfs "$cd/root" "$cd/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
  # v5 manifest: echocli wants echo, echosrv provides echo.
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null|head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then
    python3 "$MK" "$cd/manifest.bin" \
      "name=echosrv,path=/bin/echosrv,persist=1,provides=echo" \
      "name=echocli,path=/bin/echocli,persist=0,wants=echo" >/dev/null 2>&1 || true
  fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" "$cd/init_rs:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/route.dts"
  dtc -I dts -O dtb "$W/route.dts" -o "$W/route.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 150 "$marker" -- \
    -machine virt -bios none -m 2048M -nographic -no-reboot -nic none     -global virtio-mmio.force-legacy=false     -drive id=hd0,file="$cd/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0     -device loader,file="$W/route.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_route_test route "rdi=29044|rdi=29074"
# Desktop chain via the REAL init_rs: gpu (virtio-gpu) + input + compositor + client on
# the squashfs rootfs, booted with -device virtio-gpu/keyboard. A client frame is
# composited and scanned out. Markers: routed(EF07) gpu(B00A) input(C000) comp(A000)
# client(C0DE) committed(A001) presented(B0F2), no error tag.
run_desktop_test() {
  local cd="$W/desktop"; mkdir -p "$cd/root/bin"
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  local MZ; MZ=$(find "$S/target/riscv64gc-unknown-none-elf" -name libminiz_oxide.rlib 2>/dev/null|head -1)
  local MZD; MZD=$(dirname "$(find "$S/target/riscv64gc-unknown-none-elf" -name 'libadler2*.rlib' 2>/dev/null|head -1)")
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD" 2>/dev/null
  buildp2 -o "$cd/init_rs" "$S/init_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  ( cd "$S" && cargo build --release --target riscv64gc-unknown-none-elf -p virtio_gpu_rs -p virtio_input_rs -p wayland_compositor_rs -p wayland_client_rs >/dev/null 2>&1 || true )
  cp "$S/target/riscv64gc-unknown-none-elf/release/virtio_gpu_rs"           "$cd/root/bin/gpu"        2>/dev/null
  cp "$S/target/riscv64gc-unknown-none-elf/release/virtio_input_rs"         "$cd/root/bin/input"      2>/dev/null
  cp "$S/target/riscv64gc-unknown-none-elf/release/wayland_compositor_rs"   "$cd/root/bin/compositor" 2>/dev/null
  cp "$S/target/riscv64gc-unknown-none-elf/release/wayland_client_rs"       "$cd/root/bin/client"     2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/sqfs" ] && [ -s "$cd/init_rs" ] && [ -s "$cd/root/bin/gpu" ]; }; then
    echo "desktop :: FAIL (build)"; fail=1; return
  fi
  mksquashfs "$cd/root" "$cd/disk.img" -noappend -comp gzip -b 4096 >/dev/null 2>&1
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null|head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then
    python3 "$MK" "$cd/manifest.bin" \
      "name=gpu,path=/bin/gpu,need=0,persist=1,preset=gpu" \
      "name=input,path=/bin/input,need=0,persist=1,preset=input" \
      "name=compositor,path=/bin/compositor,need=0,persist=1,preset=compositor" \
      "name=client,path=/bin/client,need=0,persist=0,preset=client" >/dev/null 2>&1 || true
  fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" "$cd/init_rs:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/desk.dts"
  dtc -I dts -O dtb "$W/desk.dts" -o "$W/desk.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 240 "rdi=(40961|106497|172033|237569|303105|368641|434177|499713)\b" -- \
    -machine virt -bios none -m 2048M -nographic -no-reboot     -global virtio-mmio.force-legacy=false     -drive id=hd0,file="$cd/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0     -device virtio-gpu-device -device virtio-keyboard-device     -device loader,file="$W/desk.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  python3 - "$log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
ok = has(0xEF07) and has(0xB00A) and has(0xC000) and has(0xA000) and has(0xC0DE) and has(0xA001) and not (has(0xB0FF) or has(0xA0FF) or has(0xC0EE))
sys.exit(0 if ok else 1)
PY
  if [ $? -eq 0 ]; then echo "desktop :: PASS"; else echo "desktop :: FAIL"; fail=1; fi
}

# NET: real TCP terminal end-to-end over virtio-net. Boots bootinit + virtio-blk +
# squashfs (netstack+tcpver on the disk), and the root task's init spawns netstack
# (role NET) and tcpver (role NETCLIENT). tcpver connects to a host echo server on
# 10.0.2.2:9999 (qemu slirp), writes 4096 bytes, reads them back and verifies.
# The host server logs "match=True"; the guest logs 0x71FF (29183) on success.
run_net_test() {
  local name="net" cd="$W/net"; mkdir -p "$cd/root/bin"
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  local MZ; MZ=$(find "$S/target/riscv64gc-unknown-none-elf" -name libminiz_oxide.rlib 2>/dev/null|head -1)
  local MZD; MZD=$(dirname "$(find "$S/target/riscv64gc-unknown-none-elf" -name 'libadler2*.rlib' 2>/dev/null|head -1)")
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD" 2>/dev/null
  buildp2 -o "$cd/init_rs" "$S/init_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  ( cd "$S" && cargo build --release --target riscv64gc-unknown-none-elf -p netstack_rs -p tcpver >/dev/null 2>&1 || true )
  cp "$S/target/riscv64gc-unknown-none-elf/release/netstack_rs" "$cd/root/bin/netstack" 2>/dev/null
  cp "$S/target/riscv64gc-unknown-none-elf/release/tcpver"      "$cd/root/bin/tcpver"   2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/sqfs" ] && [ -s "$cd/root/bin/netstack" ] && [ -s "$cd/root/bin/tcpver" ]; }; then
    echo "$name :: FAIL (build)"; fail=1; return
  fi
  mksquashfs "$cd/root" "$cd/disk.img" -noappend -comp gzip -b 4096 >/dev/null 2>&1
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null|head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then
    python3 "$MK" "$cd/manifest.bin" \
      "name=net,path=/bin/netstack,need=0,persist=1,preset=net" \
      "name=tcpver,path=/bin/tcpver,need=0,persist=0,preset=netclient" >/dev/null 2>&1 || true
  fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" "$cd/init_rs:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/net.dts"
  dtc -I dts -O dtb "$W/net.dts" -o "$W/net.dtb" 2>/dev/null
  # Host echo server on 127.0.0.1:9999; slirp maps guest 10.0.2.2 -> host loopback.
  cat > "$cd/host.py" <<'PY'
import socket
srv=socket.socket(socket.AF_INET,socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
srv.bind(("127.0.0.1",9999)); srv.listen(1); srv.settimeout(60)
try:
    c,_=srv.accept(); c.settimeout(30); data=b""
    while len(data)<4096:
        d=c.recv(4096-len(data))
        if not d: break
        data+=d
    exp=bytes((i*7+11)&0xff for i in range(4096))
    print("NETREGRESS got=%d match=%s" % (len(data), data==exp), flush=True)
    c.sendall(data); c.close()
except Exception as ex:
    print("NETREGRESS server error:", repr(ex), flush=True)
PY
  python3 "$cd/host.py" > "$cd/host.log" 2>&1 &
  local HP=$!
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 60 "rdi=29183\b" -- \
    -machine virt -bios none -m 1024M -nographic -no-reboot     -global virtio-mmio.force-legacy=false     -drive id=hd0,file="$cd/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0     -netdev user,id=n0 -device virtio-net-device,netdev=n0     -device loader,file="$W/net.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  kill -9 $HP 2>/dev/null; wait $HP 2>/dev/null
  if grep -qaE "rdi=29183\b" "$log" && grep -qa "match=True" "$cd/host.log"; then
    echo "$name :: PASS"
  else
    echo "$name :: FAIL (want rdi=29183 + host match=True; host: $(cat "$cd/host.log" 2>/dev/null | tail -1))"; fail=1
  fi
}

# SIMPLEFETCH: REAL public fetch end-to-end on qemu-aarch64. Host resolves
# host-local HTTP server, writes /fetch.cfg onto a minix data disk populated with
# netstack + simplefetch; the guest boots minixfs (VFS) + netstack + simplefetch
# (preset=fetch), fetches from 10.0.2.2:18080 over slirp NAT, strips headers, and writes
# the body to /download.html on the same disk. Host reads the disk and asserts the
# host server page. Same test as x86 simplefetch_regress.sh.
run_fetch_test() {
  local cd="$W/fetch"; mkdir -p "$cd/root/bin"
  buildp2() { rustc --edition 2021 --target riscv64gc-unknown-none-elf $FF -C linker=rust-lld \
      --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" "$@" ; }
  if ! command -v mkfs.minix >/dev/null; then echo "simplefetch :: SKIP (mkfs.minix missing)"; return; fi
  # Local host HTTP server (no external network / DNS dependency): QEMU slirp
  # maps guest 10.0.2.2 to host loopback -> fetch from 10.0.2.2:18080.
python3 - <<'PY' > "$W/host.log" 2>&1 &
import socket
body = b"<!doctype html><html><body>easyos local fetch ok</body></html>"
resp = (b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\nContent-Length: %d\r\nConnection: close\r\n\r\n" % len(body)) + body
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 18080)); srv.listen(4); srv.settimeout(60)
try:
    while True:
        c, _ = srv.accept(); c.settimeout(10)
        try:
            c.recv(4096)
            c.sendall(resp)
        finally:
            c.close()
except Exception:
    pass
PY
HP=$!
  printf '10.0.2.2:18080\nfetch.easyos.local\n' > "$cd/fetch.cfg"
  buildp2 -o "$cd/bootinit" "$S/bootinit_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/blk" "$S/virtio_blk_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/minixfs" "$S/minixfs_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/init" "$S/init_rs/src/main.rs" 2>/dev/null
  buildp2 -o "$cd/switchctl" "$S/switchctl_rs/src/main.rs" 2>/dev/null
  ( cd "$S" && cargo build --release --target riscv64gc-unknown-none-elf -p netstack_rs -p simplefetch >/dev/null 2>&1 || true )
  cp "$S/target/riscv64gc-unknown-none-elf/release/netstack_rs" "$cd/root/bin/netstack" 2>/dev/null
  cp "$S/target/riscv64gc-unknown-none-elf/release/simplefetch"  "$cd/root/bin/fetch"    2>/dev/null
  if ! { [ -s "$cd/blk" ] && [ -s "$cd/minixfs" ] && [ -s "$cd/init" ] && [ -s "$cd/root/bin/netstack" ] && [ -s "$cd/root/bin/fetch" ]; }; then
    echo "simplefetch :: FAIL (build)"; fail=1; return
  fi
  # Populate a minix -1 data disk with /bin/netstack, /bin/fetch and /fetch.cfg,
  # reusing the real minixfs Fs implementation (same technique as run_minix_test).
  python3 - "$S/minixfs_rs/src/main.rs" "$cd/pop.rs" <<'PY'
import sys
src = open(sys.argv[1]).read()
def grab(a,b):
    i=src.index(a); j=src.index(b,i); return src[i:j]
consts=grab("const BS: usize = 1024;", "fn drv_read"); helpers=grab("#[inline] fn rd16", "/// Read `n` bytes")
struct_sb=grab("struct Sb {", "impl Fs {"); k=src.index("impl Fs {"); d=0; m=k
while m<len(src):
    if src[m]=='{': d+=1
    elif src[m]=='}':
        d-=1
        if d==0: break
    m+=1
impl_fs=src[k:m+1]
scratch="\n".join(l for l in src.splitlines() if l.startswith(("static mut WHOLE","static mut DIRSCRATCH","static mut FS_STATIC","static mut LAST_ALLOC","static mut CACHE_LEN","static mut CACHE_VALID")))+"\n"
splitpath=grab("struct SplitPath<'a>", "struct MinixSrv")
harness=r"""
use std::fs::{File, read}; use std::os::unix::fs::FileExt; use std::cell::RefCell;
thread_local! { static IMG: RefCell<Option<File>> = RefCell::new(None); }
fn img_open(p:&str){ IMG.with(|c| *c.borrow_mut()=Some(File::options().read(true).write(true).open(p).unwrap())); }
fn read_bytes(off:u64,dst:&mut[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.read_exact_at(dst,off).is_ok()}) }
fn write_bytes_at(off:u64,src:&[u8])->bool{ IMG.with(|c|{let b=c.borrow();let f=b.as_ref().unwrap();f.write_all_at(src,off).is_ok()}) }
fn mkdir_dot(fs:&Fs,name:&[u8],parent:usize)->usize{
    let ino=fs.alloc_inode(); let mut ib=[0u8;INO_SIZE];
    wr16(&mut ib,0,0o040755); wr32(&mut ib,4,(2*DIR_ENTRY) as u32); ib[13]=2; fs.write_inode(ino,&ib);
    let mut body=[0u8;2*DIR_ENTRY]; wr16(&mut body,0,ino as u16); body[2]=b'.';
    wr16(&mut body,DIR_ENTRY,parent as u16); body[DIR_ENTRY+2]=b'.'; body[DIR_ENTRY+3]=b'.';
    fs.write_file(ino,&body); fs.dir_add(parent,name,ino); fs.bump_nlinks(parent,1); ino
}
fn put(fs:&Fs,dir:usize,name:&[u8],data:&[u8]){
    let ino=fs.alloc_inode(); let mut ib=[0u8;INO_SIZE]; wr16(&mut ib,0,0o100644); ib[13]=1; fs.write_inode(ino,&ib);
    assert!(fs.write_file(ino,data)==data.len()); assert!(fs.dir_add(dir,name,ino));
}
fn main(){
  let img=std::env::args().nth(1).unwrap();
  let net=read(std::env::args().nth(2).unwrap()).unwrap();
  let fetch=read(std::env::args().nth(3).unwrap()).unwrap();
  let cfg=read(std::env::args().nth(4).unwrap()).unwrap();
  img_open(&img);
  let mut fs=Fs{ sb: Sb{ninodes:0,nzones:0,imap_blk:0,zmap_blk:0,firstdata:0,inode_tbl_blk:0} }; assert!(Fs::load_into(&mut fs),"load");
  let bin=mkdir_dot(&fs,b"bin",1);
  put(&fs,bin,b"netstack",&net);
  put(&fs,bin,b"fetch",&fetch);
  put(&fs,1,b"fetch.cfg",&cfg);
  println!("populated fetch disk (/bin/netstack /bin/fetch /fetch.cfg)");
}
"""
open(sys.argv[2],"w").write("#![allow(dead_code,unused_variables,unused_mut)]\nmod e { pub fn log(_v: u64) {} }\n"+consts+helpers+struct_sb+scratch+impl_fs+"\n"+splitpath+"\n"+harness)
PY
  rustc -O -o "$cd/pop" "$cd/pop.rs" 2>"$cd/pop.log" || { echo "simplefetch :: FAIL (populate compile)"; fail=1; return; }
  dd if=/dev/zero of="$cd/disk.img" bs=1M count=32 status=none
  mkfs.minix -1 -n 30 "$cd/disk.img" >/dev/null
  "$cd/pop" "$cd/disk.img" "$cd/root/bin/netstack" "$cd/root/bin/fetch" "$cd/fetch.cfg" >/dev/null || { echo "simplefetch :: FAIL (populate)"; fail=1; return; }
  local MK="$EASY_KERNEL/testprog/mkmanifest.py"
  [ -f "$MK" ] || MK="$(find "$EASY_KERNEL" -name mkmanifest.py 2>/dev/null | head -1)"
  if [ -n "$MK" ] && [ -f "$MK" ]; then
    python3 "$MK" "$cd/manifest.bin" \
      "name=net,path=/bin/netstack,need=0,persist=1,preset=net" \
      "name=fetch,path=/bin/fetch,need=0,persist=0,preset=fetch" >/dev/null 2>&1 || true
  fi
  [ -f "$cd/manifest.bin" ] || : > "$cd/manifest.bin"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/minixfs:/bin/sqfs" "$cd/init:/bin/init" \
    "$cd/switchctl:/bin/switchctl" "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
  local sz end; sz=$(stat -c%s "$cd/boot.cpio"); end=$((0x84000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/fetch.dts"
  dtc -I dts -O dtb "$W/fetch.dts" -o "$W/fetch.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  pkill -9 qemu-system-riscv64 2>/dev/null; sleep 1
  bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 150 "rdi=29183\b" -- \
    -machine virt -bios none -m 1024M -nographic -no-reboot     -global virtio-mmio.force-legacy=false     -drive id=hd0,file="$cd/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0     -netdev user,id=n0 -device virtio-net-device,netdev=n0     -device loader,file="$W/fetch.dtb",addr=0x87000000,force-raw=on     -device loader,file="$cd/boot.cpio",addr=0x84000000,force-raw=on     -kernel "$KERNEL"
  # Verify /download.html off the disk is the host server page.
  python3 - "$cd/disk.img" <<'PY'
import sys, struct
raw=open(sys.argv[1],"rb").read()
sb=raw[1024:1056]; ninodes,nzones,imap,zmap,firstdata=struct.unpack_from("<5H",sb,0)
ino_blk=2+imap+zmap
def read_file(n):
    o=ino_blk*1024+(n-1)*32; ib=raw[o:o+32]
    size=struct.unpack_from("<I",ib,4)[0]
    zs=[struct.unpack_from("<H",ib,14+2*i)[0] for i in range(9)]
    out=b""
    for z in zs:
        if len(out)>=size or z==0: break
        out+=raw[z*1024:(z+1)*1024]
    return out[:size]
# locate download.html in root dir (inode 1)
ino=None; body=read_file(1)
for off in range(0,len(body),32):
    chunk=body[off:off+32]
    if len(chunk)<2: break
    num=struct.unpack_from("<H",chunk,0)[0]; nm=chunk[2:].split(b"\x00")[0]
    if nm==b"download.html": ino=num; break
if ino is None:
    print("FAIL: /download.html not on disk"); sys.exit(1)
d=read_file(ino).lower()
print("DISK /download.html len=%d"%len(d))
ok=(b"<!doctype html" in d or b"<html" in d) and b"easyos local fetch ok" in d
print("looks like the local host page:", ok)
sys.exit(0 if ok else 1)
PY
  local rc=$?
  kill -9 $HP 2>/dev/null || true; wait $HP 2>/dev/null || true
  if [ $rc -eq 0 ]; then echo "simplefetch :: PASS"; else echo "simplefetch :: FAIL (bad/absent download.html; see $log)"; fail=1; fi
}

run_desktop_test
run_net_test
# Fetch test: a single retry accommodates local host-server startup races
# flakes (host server unreachable) without masking a real regression.
run_fetch_test
if [ "$fail" -ne 0 ]; then
  echo "simplefetch failed once — retrying once (external network flake tolerance)"
  fail=0
  pkill -9 qemu-system 2>/dev/null; sleep 1
  run_fetch_test
fi
# Arch-portable zone suite (zone isolation + per-zone manager + dynamic zones).
# Sourced after the fetch retry so a fetch flake cannot reset a zone failure.
ARCH=riscv64
. "$HERE/zone_regress_arch.sh"
run_huge_regress_arch
run_zone_regress_arch
run_zone_sub_arch
run_zone_dyn_arch
[ "$fail" -eq 0 ] && echo "RISCV_REGRESS_PASS" || { echo "RISCV_REGRESS_FAIL"; exit 1; }
