#!/usr/bin/env bash
# fs_regress.sh — rigorous fs regression. Build a squashfs with every size class,
# boot the product chain with fsver as /bin/init, verify each file len + FNV-1a.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S=${EASY_USERLAND}/build/deps/easy-os-servers
U=${EASY_USERLAND}/build
TGT=${EASY_USERLAND}/build/deps/easy-os-servers/target/x86_64-unknown-none/release
# Keep build/ in sync with the freshly-built target/ (otherwise a stale sqfs/blk
# binary from a previous build runs in-guest). Same guard as the minix tests.
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs fsver; do
  [ -x "$TGT/$b" ] && cp -f "$TGT/$b" "$U/$b.elf"
done
K=${EASY_KERNEL}
W=/tmp/fsreg
rm -rf "$W"; mkdir -p "$W/root"
cd "$W/root"
printf "hello\n" > small.txt
: > empty.txt
python3 - <<PY
open("frag.txt","wb").write(bytes((i*5+1)&0xff for i in range(3000)))
open("direct7k.bin","wb").write(bytes((i*7+3)&0xff for i in range(7168)))
open("multi.bin","wb").write(bytes((i*11+7)&0xff for i in range(65536)))
open("big1m.bin","wb").write(bytes((i*3+9)&0xff for i in range(1048576)))
open("huge.bin","wb").write(bytes((i*13+2)&0xff for i in range(4000000)))
# sparse file with holes -> mksquashfs stores it as an EXTENDED (type 9) inode.
# Reading it exercises sqfs extended-inode file_size(@16) + read_range type-9 (#14).
import os
sv=bytearray(300000)
for i in range(0,3000): sv[i]=(i*17+9)&0xff          # head block
for i in range(100000,103000): sv[i]=(i*17+9)&0xff   # middle block
for i in range(297000,300000): sv[i]=(i*17+9)&0xff   # tail block
open("sparse.bin","wb").write(bytes(sv))
PY
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
for s in bootinit_rs sqfs_rs virtio_blk_rs switchctl_rs; do strip -s -o "/tmp/f_$s.elf" "$U/$s.elf" 2>/dev/null || true; done
strip -s -o /tmp/f_fsver.elf "$U/fsver.elf"
python3 ${EASY_KERNEL}/testprog/mkmanifest.py /tmp/manifest.bin "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true
python3 ${EASY_USERLAND}/tools/mkcpio.py /tmp/fsboot.cpio /tmp/f_bootinit_rs.elf:/init /tmp/f_virtio_blk_rs.elf:/bin/blk /tmp/f_sqfs_rs.elf:/bin/sqfs /tmp/f_fsver.elf:/bin/init /tmp/f_switchctl_rs.elf:/bin/switchctl /tmp/manifest.bin:/etc/manifest DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" /tmp/fsreg.log 120 "rdi=25087" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd /tmp/fsboot.cpio -kernel "$K/build/kernel.elf"
python3 "$HERE/fsreg_verify.py"
