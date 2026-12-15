#!/usr/bin/env bash
# fs_conc_regress.sh — CONCURRENT multi-client fs regression. Boots the sqfs
# dataspace server + fsconcver as init. fsconcver records each file's canonical
# (len,fnv), then spawns TWO threads that hammer the SAME shared fs req/rep
# endpoints concurrently, re-reading every file 25x and requiring byte-identical
# results each pass. A crossed reply between the two clients fails the check.
# Success = FSCONC_OK (0x635A).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S=${EASY_USERLAND}/build/deps/easy-os-servers
U=${EASY_USERLAND}/build
TGT=$S/target/x86_64-unknown-none/release
# Rebuild the session server + embedded worker so the test never runs stale ELFs.
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
( cd "$S" && cargo build --release --offline -p fsconcver --bin fsconc_worker >/dev/null 2>&1 && cp -f "$TGT/fsconc_worker" fsconcver/src/fsconc_worker.elf && cargo build --release --offline -p fsconcver --bin fsconcver >/dev/null 2>&1 && cp -f "$TGT/fsconcver" "$U/fsconcver.elf" )
K=${EASY_KERNEL}
W=/tmp/fsconc
for b in bootinit_rs sqfs_rs virtio_blk_rs switchctl_rs fsconcver; do
  [ -x "$TGT/$b" ] && cp -f "$TGT/$b" "$U/$b.elf"
done
rm -rf "$W"; mkdir -p "$W/root"
cd "$W/root"
printf "hello\n" > small.txt
python3 - <<PY
open("frag.txt","wb").write(bytes((i*5+1)&0xff for i in range(3000)))
open("direct7k.bin","wb").write(bytes((i*7+3)&0xff for i in range(7168)))
open("multi.bin","wb").write(bytes((i*11+7)&0xff for i in range(65536)))
open("big1m.bin","wb").write(bytes((i*3+9)&0xff for i in range(1048576)))
open("huge.bin","wb").write(bytes((i*13+2)&0xff for i in range(4000000)))
PY
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
for s in bootinit_rs sqfs_rs virtio_blk_rs switchctl_rs; do strip -s -o "/tmp/fc_$s.elf" "$U/$s.elf"; done
strip -s -o /tmp/fc_fsconcver.elf "$U/fsconcver.elf"
python3 ${EASY_KERNEL}/testprog/mkmanifest.py "$W/manifest.bin" "name=x,path=/bin/none,need=0,persist=0" >/dev/null 2>&1 || true
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/fc_bootinit_rs.elf:/init /tmp/fc_virtio_blk_rs.elf:/bin/blk /tmp/fc_sqfs_rs.elf:/bin/sqfs \
  /tmp/fc_fsconcver.elf:/bin/init /tmp/fc_switchctl_rs.elf:/bin/switchctl "$W/manifest.bin:/etc/manifest" \
  DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 150 "rdi=25434|rdi=25435" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def first(t): 
  xs=[v for v in vals if (v&0xffff)==t]; return xs[0] if xs else None
up = first(0x6351) is not None
canon = first(0x6356) is not None
ok = first(0x635A) is not None
bad = first(0x635B) is not None
passc = first(0x6358); badc = first(0x6359)
print(f"FSCONC: up={up} canonical={canon} pass={((passc>>16)&0xffff) if passc else 0} bad={((badc>>16)&0xffff) if badc else 0} ok={ok} fbad={bad}")
good = up and canon and ok and not bad
print("SEQ: FS_CONC_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
