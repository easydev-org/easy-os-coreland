#!/usr/bin/env bash
# zone_dyn_regress.sh — dynamic zone create/destroy (like `docker run`).
#
# Boots the REAL init with a v3 manifest that declares one root-zone service:
#   zoneadm (ifaces=zone-admin) — it builds a v3 fragment for a NEW zone "dyn",
#   sends CREATE_ZONE with that fragment as a SharedPage cap, waits, then sends
#   DESTROY_ZONE.
#
# Expected:
#   - init logs EF63 with id 1 (CREATE_ZONE succeeded, manager spawned)
#   - the dynamic zone's manager logs 6390 UP / 6394 CFG_OK / 6392 SPAWNED
#   - zonever inside the dynamic zone logs 63B0 ZONE_DYN_OK
#   - zoneadm logs 63D0 ZONEADM_DONE after DESTROY_ZONE; init logs EF64 with 1
# Success = ZONE_DYN_ALL_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/zonesub
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin" "$W/root/etc"
( cd "$S" \
  && cargo build --release --offline -p zoneadm --bin zoneadm >/dev/null 2>&1 \
  && cargo build --release --offline -p zonemgr_rs --bin zonemgr >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echosrv2 >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin zonever >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin sleepy >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin subver >/dev/null 2>&1 )
python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  "name=netstack,path=/bin/netstack,persist=1,preset=net" \
  "name=zoneadm,path=/bin/zoneadm,persist=0,ifaces=zone-admin"
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  [ -x "$TGT/$b" ] && strip -s -o "/tmp/zd_$b.elf" "$TGT/$b"
done
cp "$TGT/netstack_rs" "$W/netstack"
strip -s -o "$W/root/bin/netstack" "$W/netstack"
for n in zoneadm zonemgr echosrv2 zonever sleepy subver; do
  strip -s -o "$W/$n" "$TGT/$n"
  cp "$W/$n" "$W/root/bin/$n"
done
# Subzone fragment for the dynamic zone manager's OP_SUBZONE path.
python3 "$K/testprog/mkmanifest.py" "$W/zone-sub.manifest" \
  "name=subsleepy,path=/bin/sleepy,persist=1" \
  "name=subver,path=/bin/subver,persist=0,ifaces=fs-open-send,net-session:9997"
mkdir -p "$W/root/z/dyn" "$W/root/z/b" "$W/root/z/sub"
printf A > "$W/root/z/dyn/inside.txt"
printf B > "$W/root/z/b/inside.txt"
printf A > "$W/root/z/sub/inside.txt"
printf T > "$W/root/top.txt"
strip -s -o "$W/netstack" "$TGT/netstack_rs"
cp "$W/netstack" "$W/root/bin/netstack"
cp "$W/zone-sub.manifest" "$W/root/etc/zone-sub.manifest"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/zd_bootinit_rs.elf:/init /tmp/zd_virtio_blk_rs.elf:/bin/blk /tmp/zd_sqfs_rs.elf:/bin/sqfs \
  /tmp/zd_init_rs.elf:/bin/init /tmp/zd_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 150 "rdi=25552" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def first_hi(t):
    for v in vals:
        if (v&0xffff)==t: return (v>>16)&0xffff
    return None
created = first_hi(0xEF63) == 1
mgr_up  = has(0x6390)
cfg_ok  = has(0x6394)
spawned = has(0x6392)
dyn_ok  = has(0x63B0)
sub     = has(0x63B1)
denied_priv = has(0x63B2) and has(0x6396)
quota_ok = has(0x63B3)
upd_ok   = has(0x63B5) and has(0x6398) and has(0x639A)
mem_ok   = has(0x63B8)
ns_ok    = has(0x63B9) and has(0x63D2) and has(0x63D3) and has(0x63D4)
res_ok   = has(0x63BA)
sc_ok    = has(0x63BB)
argv_ok  = has(0x63BC)
fs_ok    = has(0x63BD)
net_ok   = has(0x63D5)
netq_ok  = has(0x63D6)
done    = has(0x63D0)
destroyed = first_hi(0xEF64) == 1
def sub_ok(t):
    for v in vals:
        if (v&0xffff)==t: return ((v>>16)&1)==1
    return False
sub_iso = sub_ok(0x63F0)  # subzone inherits fs/net isolation (subver)
print("zone_dyn: created=%s mgr_up=%s cfg_ok=%s spawned=%s sub=%s denied=%s quota=%s upd=%s mem=%s ns=%s res=%s sc=%s argv=%s fs=%s net=%s netq=%s sub_iso=%s dyn_ok=%s done=%s destroyed=%s" %
      (created, mgr_up, cfg_ok, spawned, sub, denied_priv, quota_ok, upd_ok, mem_ok, ns_ok, res_ok, sc_ok, argv_ok, fs_ok, net_ok, netq_ok, sub_iso, dyn_ok, done, destroyed))
ok = created and mgr_up and cfg_ok and spawned and sub and denied_priv and quota_ok and upd_ok and mem_ok and ns_ok and res_ok and sc_ok and argv_ok and fs_ok and net_ok and netq_ok and sub_iso and dyn_ok and done and destroyed
print("SEQ: ZONE_DYN_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
