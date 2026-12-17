#!/usr/bin/env bash
# zone_regress.sh — zone isolation + explicit cross-zone edges (manifest v2).
#
# Zone = capability isolation + independent address space + own init subtree
# (policy boundary, not a kernel object; easy-os-userland#3). This test boots the
# REAL init_rs with a v2 manifest declaring three zones:
#
#   zone a: echosrv (provides "echo") + echocli (wants "echo")
#   zone b: echocli (wants "echo")            <- NO provider in zone b
#   zone c: echocli (wants "a::echo")         <- explicit cross-zone edge to a
#
# Expected:
#   - cli in zone a resolves zone a's echo  -> 0x7174 CLI_OK   (in-zone routing)
#   - cli in zone b does NOT see zone a     -> 0x7171 (no endpoint_named)
#                                              + EF2F WANT_UNRESOLVED
#   - cli in zone c reaches zone a via the explicit "a::echo" edge -> 0x7174
# Success = ZONE_ALL_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/zonereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
( cd "$S" \
  && cargo build --release --offline -p routever --bin echosrv >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echocli >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echocli2 >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echosrv2 >/dev/null 2>&1 )
# v2 manifest with zone= per service. "a::echo" is the explicit cross-zone edge.
python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  "name=srva,zone=a,path=/bin/echosrv,persist=1,provides=echo" \
  "name=srva2,zone=a,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=clia,zone=a,path=/bin/echocli,persist=0,wants=echo" \
  "name=clib,zone=b,path=/bin/echocli,persist=0,wants=echo" \
  "name=clic,zone=c,path=/bin/echocli2,persist=0,wants=a::echo2"
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  [ -x "$TGT/$b" ] && strip -s -o "/tmp/z_$b.elf" "$TGT/$b"
done
strip -s -o "$W/echosrv" "$TGT/echosrv"
strip -s -o "$W/echosrv2" "$TGT/echosrv2"
strip -s -o "$W/echocli" "$TGT/echocli"
strip -s -o "$W/echocli2" "$TGT/echocli2"
mkdir -p "$W/root/bin"
cp "$W/echosrv" "$W/root/bin/echosrv"
cp "$W/echosrv2" "$W/root/bin/echosrv2"
cp "$W/echocli" "$W/root/bin/echocli"
cp "$W/echocli2" "$W/root/bin/echocli2"
printf "x\n" > "$W/root/placeholder.txt"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/z_bootinit_rs.elf:/init /tmp/z_virtio_blk_rs.elf:/bin/blk /tmp/z_sqfs_rs.elf:/bin/sqfs \
  /tmp/z_init_rs.elf:/bin/init /tmp/z_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 20 "" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def count(t): return sum(1 for v in vals if (v&0xffff)==t)
# The early-exit marker may stop QEMU right after the FIRST 7174; the two in-zone/
# edge clients can run concurrently, so accept >=1 7174 when 7171 is present and
# the unresolved want was logged, but re-check the full log on PASS.
in_zone = has(0x7174)       # clia (zone a) reached zone a's "echo"
cross_zone = has(0x7184)    # clic (zone c) reached zone a via "a::echo2"
blocked = has(0x7171)       # clib (zone b) got NO endpoint for "echo"
unresolved = has(0xEF2F)    # init logged WANT_UNRESOLVED for zone b
ok = in_zone and cross_zone and blocked and unresolved
print("zone_regress: in_zone=%s cross_zone=%s blocked=%s unresolved=%s" % (in_zone, cross_zone, blocked, unresolved))
sys.exit(0 if ok else 1)
PY
if [ $? -eq 0 ]; then echo "SEQ: ZONE_ALL_PASS"; else echo "SEQ: ZONE_FAIL"; exit 1; fi
