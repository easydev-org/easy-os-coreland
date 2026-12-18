#!/usr/bin/env bash
# zone_sub_regress.sh — per-zone manager + private manifest fragment + dynamic spawn.
#
# Boots the REAL init with a v3 manifest that declares:
#   - a zone "a" whose manager is /bin/zonemgr, whose private fragment lives at
#     /etc/zone-a.manifest and declares two services: echosrv (provides "echo")
#     and zonever (the verifier client, which talks to the manager's zone-ctl).
#   - the manager service itself in the root zone, with ifaces=zone-cfg-region
#     and fs-open-send so init copies the fragment into a region only it holds.
#
# Expected:
#   - init logs EF60 (zones parsed) and EF61 (zone-cfg region granted to manager)
#   - the manager logs 6390 UP, 6394 CFG_OK, 6392 SPAWNED and 6395 count
#   - zonever runs inside zone a: spawns a dynamic service via zone-ctl, sees the
#     count go up, kills it, sees the count return -> 0x63B0 ZONE_DYN_OK
# Success = ZONE_SUB_ALL_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/zonesub
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin" "$W/root/etc"
( cd "$S" \
  && cargo build --release --offline -p zonemgr_rs --bin zonemgr >/dev/null 2>&1 \
  && cargo build --release --offline -p routever --bin echosrv2 >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin zonever >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin sleepy >/dev/null 2>&1 \
  && cargo build --release --offline -p zonever --bin subver >/dev/null 2>&1 )
# The zone's private fragment (v3, zone field omitted — the manager supplies its
# own zone implicitly): echosrv2 provides "echo2"; zonever wants "echo2".
python3 "$K/testprog/mkmanifest.py" "$W/zone-a.manifest" \
  "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
  "name=ver,path=/bin/zonever,persist=0,wants=echo2,ifaces=subzone-admin,fs-open-send,net-session:9999,blk-data-rw,net-device"
# Subzone fragment (used by zonemgr OP_SUBZONE): one sleepy service.
python3 "$K/testprog/mkmanifest.py" "$W/zone-sub.manifest" \
  "name=subsleepy,path=/bin/sleepy,persist=1" \
  "name=subver,path=/bin/subver,persist=0,ifaces=fs-open-send,net-session:9997"
# Global manifest: zone "a" + its manager in the root zone.
python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  --zone "a,cfg=/etc/zone-a.manifest,manager=zonemgr" \
  "name=netstack,path=/bin/netstack,persist=1,preset=net" \
  "name=zonemgr,path=/bin/zonemgr,persist=1,ifaces=zone-cfg-region,fs-open-send,net-open-send,net-policy-send,blk-data-rw"
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  [ -x "$TGT/$b" ] && strip -s -o "/tmp/zs_$b.elf" "$TGT/$b"
done
strip -s -o "$W/zonemgr" "$TGT/zonemgr"
strip -s -o "$W/echosrv2" "$TGT/echosrv2"
strip -s -o "$W/zonever" "$TGT/zonever"
strip -s -o "$W/sleepy" "$TGT/sleepy"
strip -s -o "$W/subver" "$TGT/subver"
strip -s -o "$W/netstack" "$TGT/netstack_rs"
strip -s -o "$W/sleepy" "$TGT/sleepy"
strip -s -o "$W/netstack" "$TGT/netstack_rs"
cp "$W/zonemgr" "$W/root/bin/zonemgr"
cp "$W/echosrv2" "$W/root/bin/echosrv2"
cp "$W/zonever" "$W/root/bin/zonever"
cp "$W/sleepy" "$W/root/bin/sleepy"
cp "$W/netstack" "$W/root/bin/netstack"
cp "$TGT/netstack_rs" "$W/netstack"
strip -s -o "$W/root/bin/netstack" "$W/netstack"
mkdir -p "$W/root/z/a" "$W/root/z/b" "$W/root/z/sub"
printf A > "$W/root/z/a/inside.txt"
printf B > "$W/root/z/b/inside.txt"
printf A > "$W/root/z/sub/inside.txt"
printf T > "$W/root/top.txt"
cp "$W/zone-sub.manifest" "$W/root/etc/zone-sub.manifest"
cp "$W/sleepy" "$W/root/bin/sleepy"
cp "$TGT/netstack_rs" "$W/netstack"
strip -s -o "$W/root/bin/netstack" "$W/netstack"
cp "$W/zone-a.manifest" "$W/root/etc/zone-a.manifest"
cp "$W/subver" "$W/root/bin/subver"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 ${EASY_USERLAND}/tools/mkcpio.py "$W/boot.cpio" \
  /tmp/zs_bootinit_rs.elf:/init /tmp/zs_virtio_blk_rs.elf:/bin/blk /tmp/zs_sqfs_rs.elf:/bin/sqfs \
  /tmp/zs_init_rs.elf:/bin/init /tmp/zs_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 120 "rdi=25520" -- \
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
zones_parsed = first_hi(0xEF60) == 1
cfg_granted  = has(0xEF61)
mgr_up       = has(0x6390)
cfg_ok       = has(0x6394)
dyn_ok       = has(0x63B0)
spawned      = has(0x6392)
sub_spawned  = has(0x63B1)
denied_priv  = has(0x63B2) and has(0x6396)  # privileged op denied on plain zone-ctl
quota_ok     = has(0x63B3)  # per-zone dynamic quota enforced
upd_ok       = has(0x63B5) and has(0x6398) and has(0x639A)  # hot update + rollback
mem_ok       = has(0x63B8)  # per-zone memory quota enforced
ns_ok        = has(0x63B9) and has(0x63D2) and has(0x63D3) and has(0x63D4)  # zone-scoped nameserver
res_ok       = has(0x63BA) and has(0x63DA)  # per-zone resource forwarding/denial
sc_ok        = has(0x63BB)  # per-zone SC quota
argv_ok      = has(0x63BC)  # zone argv/env startup channel
fs_ok        = has(0x63BD)  # per-zone fs session-root isolation
net_ok       = has(0x63D5)  # per-zone network ACL (allow 9999, deny 9998/1; no raw net-device)
netq_ok      = has(0x63D6)  # per-zone network connection quota
def sub_ok(t):
    for v in vals:
        if (v&0xffff)==t: return ((v>>16)&1)==1
    return False
sub_iso      = sub_ok(0x63F0)  # subzone inherits fs/net isolation (subver)
print("zone_sub: zones=%s cfg_granted=%s mgr_up=%s cfg_ok=%s spawned=%s sub=%s denied=%s quota=%s upd=%s mem=%s ns=%s res=%s sc=%s argv=%s fs=%s net=%s netq=%s sub_iso=%s dyn_ok=%s" %
      (zones_parsed, cfg_granted, mgr_up, cfg_ok, spawned, sub_spawned, denied_priv, quota_ok, upd_ok, mem_ok, ns_ok, res_ok, sc_ok, argv_ok, fs_ok, net_ok, netq_ok, sub_iso, dyn_ok))
ok = zones_parsed and cfg_granted and mgr_up and cfg_ok and spawned and sub_spawned and denied_priv and quota_ok and upd_ok and mem_ok and ns_ok and res_ok and sc_ok and argv_ok and fs_ok and net_ok and netq_ok and sub_iso and dyn_ok
print("SEQ: ZONE_SUB_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
