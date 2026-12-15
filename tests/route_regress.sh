#!/usr/bin/env bash
# route_regress.sh — NAMED SERVICE-SESSION routing (manifest v5, Genode model).
#
# Two third-party services, built with no knowledge of each other:
#   echosrv declares provides="echo";  echocli declares wants="echo".
# The REAL init_rs reads the manifest and connects them BY NAME (route_provides_wants)
# without interpreting their protocol; they then speak an app protocol (41->42).
# Success = ROUTE_ALL_PASS. Proves arbitrary services interconnect by name.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/routereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild the two services against current code.
( cd "$S" \
  && cargo build --release --offline -p routever --bin echosrv >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echocli >/dev/null 2>&1 )
# v5 manifest: echocli WANTS "echo"; echosrv PROVIDES "echo". No ifaces (pure name).
python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  "name=echosrv,path=/bin/echosrv,persist=1,provides=echo" \
  "name=echocli,path=/bin/echocli,persist=0,wants=echo"
# Package the boot chain: bootinit as /init, real init_rs as /bin/init, the two
# services, and a (trivial) rootfs with the manifest + disk.
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  [ -x "$TGT/$b" ] && strip -s -o "/tmp/f_$b.elf" "$TGT/$b"
done
strip -s -o "$W/echosrv" "$TGT/echosrv"
strip -s -o "$W/echocli" "$TGT/echocli"
# The services are loaded by init FROM THE SQUASHFS ROOTFS (via load_from_fs), so
# they must live on the disk image, not just in the cpio. Build a disk root that
# carries /bin/echosrv, /bin/echocli.
strip -s -o "$W/echosrv" "$TGT/echosrv"
strip -s -o "$W/echocli" "$TGT/echocli"
mkdir -p "$W/root/bin"
cp "$W/echosrv" "$W/root/bin/echosrv"
cp "$W/echocli" "$W/root/bin/echocli"
printf "x\n" > "$W/root/placeholder.txt"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
# The cpio carries only the boot chain (kernel userland), not the services.
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/f_bootinit_rs.elf:/init /tmp/f_virtio_blk_rs.elf:/bin/blk /tmp/f_sqfs_rs.elf:/bin/sqfs \
  /tmp/f_init_rs.elf:/bin/init /tmp/f_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 30 "rdi=29044|rdi=29074" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="/tmp/routereg/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
routed=has(0xEF07); srv=has(0x7160); cli=has(0x7170)
cliok=has(0x7174); srvok=has(0x7162); clifail=has(0x717F)
print(f"route: init_routed={routed} srv_up={srv} cli_up={cli} cli_ok={cliok} srv_served={srvok} cli_fail={clifail}")
good=routed and srv and cli and cliok and srvok and not clifail
print("SEQ: ROUTE_ALL_PASS" if good else "SEQ: FAIL")
if not good:
    print("---- serial tail ----")
    print("\n".join(d.splitlines()[-24:]))
sys.exit(0 if good else 1)
PY
