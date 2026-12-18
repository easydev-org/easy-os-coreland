#!/usr/bin/env bash
# zone_regress_arch.sh — arch-portable zone suite (zone / zone_sub / zone_dyn)
# sourced by run_regress_aarch64.sh and run_regress_riscv.sh.
#
# Uses the arch variables already set by the runner:
#   W, S, HERE, KERNEL, EASY_KERNEL, EASY_USERLAND, FF
# Assumes "$W/libeasyrt.rlib" and "$W/libmanifest.rlib" exist.
if [ "${ARCH:-}" = aarch64 ] || [ "${TARGET:-}" = aarch64-unknown-none ]; then
  ARCH=aarch64; TARGET=aarch64-unknown-none
else
  ARCH=riscv64; TARGET=riscv64gc-unknown-none-elf
fi
S="$EASY_USERLAND/build/deps/easy-os-servers"

_zone_buildp() { # out srcpath
  local out="$1" src="$2"; shift 2
  rustc --edition 2021 --target "$TARGET" $FF -C linker=rust-lld \
    --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" \
    "$@" -o "$out" "$src" 2>/dev/null
}

_zone_dtb() { # cd -> sets DTB
  local cd="$1" sz end
  sz=$(stat -c%s "$cd/boot.cpio")
  if [ "$ARCH" = aarch64 ]; then
    end=$((0x44000000+sz))
    sed "s|chosen {|chosen { linux,initrd-start = <0x44000000>; linux,initrd-end = <0x$(printf %x $end)>;|" \
      "$W/base.dts" > "$cd/t.dts"
  else
    end=$((0x84000000+sz))
    sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" \
      "$W/base.dts" > "$cd/t.dts"
  fi
  dtc -I dts -O dtb "$cd/t.dts" -o "$cd/t.dtb" 2>/dev/null
  DTB="$cd/t.dtb"
}

_zone_qemu() { # log max marker cpio dtb img
  local log="$1" max="$2" marker="$3" cpio="$4" dtb="$5" img="$6"
  if [ "$ARCH" = aarch64 ]; then
    bash "$HERE/_qemu_run_arch.sh" qemu-system-aarch64 "$log" "$max" "$marker" -- \
      -machine virt,secure=on -cpu cortex-a57 -m 1024M -nographic -no-reboot \
      -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
      -global virtio-mmio.force-legacy=false \
      -drive id=hd0,file="$img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
      -device loader,file="$dtb",addr=0x48000000,force-raw=on \
      -device loader,file="$cpio",addr=0x44000000,force-raw=on \
      -kernel "$KERNEL"
  else
    pkill -9 qemu-system-riscv64 2>/dev/null || true; sleep 1
    bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" "$max" "$marker" -- \
      -machine virt -bios none -m 1024M -nographic -no-reboot \
      -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
      -global virtio-mmio.force-legacy=false \
      -drive id=hd0,file="$img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
      -device loader,file="$dtb",addr=0x87000000,force-raw=on \
      -device loader,file="$cpio",addr=0x84000000,force-raw=on \
      -kernel "$KERNEL"
  fi
}

_zone_common_bins() { # outdir
  local cd="$1" MZ MZD
  _zone_buildp "$cd/bootinit" "$S/bootinit_rs/src/main.rs"
  _zone_buildp "$cd/blk" "$S/virtio_blk_rs/src/main.rs"
  MZ=$(find "$S/target/$TARGET" -name libminiz_oxide.rlib 2>/dev/null | head -1)
  MZD=$(dirname "$(find "$S/target/$TARGET" -name 'libadler2*.rlib' 2>/dev/null | head -1)")
  _zone_buildp "$cd/sqfs" "$S/sqfs_rs/src/main.rs" --extern miniz_oxide="$MZ" -L "$MZD"
  _zone_buildp "$cd/init" "$S/init_rs/src/main.rs"
  _zone_buildp "$cd/switchctl" "$S/switchctl_rs/src/main.rs"
  ( cd "$S" && cargo build --release --target "$TARGET" -p netstack_rs >/dev/null 2>&1 || true )
  cp -f "$S/target/$TARGET/release/netstack_rs" "$cd/netstack" 2>/dev/null || true
}

_zone_cpio() { # cd
  local cd="$1"
  python3 "$EASY_USERLAND/tools/mkcpio.py" "$cd/boot.cpio" \
    "$cd/bootinit:/init" "$cd/blk:/bin/blk" "$cd/sqfs:/bin/sqfs" \
    "$cd/init:/bin/init" "$cd/switchctl:/bin/switchctl" \
    "$cd/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
}

_zone_sqwfs() { # cd imgout
  local cd="$1" out="$2"
  mksquashfs "$cd/root" "$out" -noappend -comp gzip -b 131072 >/dev/null 2>&1
}

# ---------- huge_regress: seL4-sized 2 MiB Frame (arch-portable) ----------
run_huge_regress_arch() {
  local cd="$W/huge"; mkdir -p "$cd"
  _zone_buildp "$cd/huge_guest" "$S/hugever/src/guest.rs"
  cp -f "$cd/huge_guest" "$S/hugever/src/huge_guest.elf"
  _zone_buildp "$cd/root" "$S/hugever/src/main.rs"
  ( cd "$S" && git checkout -- "*.elf" 2>/dev/null || true )
  if ! [ -s "$cd/root" ]; then echo "huge_regress :: FAIL (build)"; fail=1; return; fi
  local log="$cd/serial.log"; : > "$log"
  local sz end
  if [ "$ARCH" = aarch64 ]; then
    sz=$(stat -c%s "$cd/root"); end=$((0x44000000+sz))
    sed "s|chosen {|chosen { linux,initrd-start = <0x44000000>; linux,initrd-end = <0x$(printf %x $end)>;|" \
      "$W/base.dts" > "$cd/t.dts"
    dtc -I dts -O dtb "$cd/t.dts" -o "$cd/t.dtb" 2>/dev/null
    bash "$HERE/_qemu_run_arch.sh" qemu-system-aarch64 "$log" 40 "rdi=29169|rdi=29168|rdi=29170|rdi=29171|rdi=29172|rdi=29173|rdi=29174|rdi=29175|rdi=29176" -- \
      -machine virt,secure=on -cpu cortex-a57 -m 256M -nographic -no-reboot -nic none \
      -device loader,file="$cd/t.dtb",addr=0x48000000,force-raw=on \
      -device loader,file="$cd/root",addr=0x44000000,force-raw=on \
      -kernel "$KERNEL"
  else
    sz=$(stat -c%s "$cd/root"); end=$((0x84000000+sz))
    sed "s|chosen {|chosen { linux,initrd-start = <0x84000000>; linux,initrd-end = <0x$(printf %x $end)>;|" \
      "$W/base.dts" > "$cd/t.dts"
    dtc -I dts -O dtb "$cd/t.dts" -o "$cd/t.dtb" 2>/dev/null
    pkill -9 qemu-system-riscv64 2>/dev/null || true; sleep 1
    bash "$HERE/_qemu_run_arch.sh" qemu-system-riscv64 "$log" 40 "rdi=29169|rdi=29168|rdi=29170|rdi=29171|rdi=29172|rdi=29173|rdi=29174|rdi=29175|rdi=29176" -- \
      -machine virt -bios none -m 512M -nographic -no-reboot -nic none \
      -device loader,file="$cd/t.dtb",addr=0x87000000,force-raw=on \
      -device loader,file="$cd/root",addr=0x84000000,force-raw=on \
      -kernel "$KERNEL"
  fi
  python3 - "$log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
ok = any((v&0xffff)==0x71f1 and ((v>>16)&7)==7 for v in vals)
print("huge_regress: ok=%s" % ok)
sys.exit(0 if ok else 1)
PY
  if [ $? -eq 0 ]; then echo "huge_regress :: PASS"; else echo "huge_regress :: FAIL (want 0x71F1 ok+saw_e0+saw_e1)"; fail=1; fi
}

# ---------- zone_regress: zone isolation + cross-zone edges ----------
run_zone_regress_arch() {
  local cd="$W/zone_reg"; mkdir -p "$cd/root/bin"
  _zone_common_bins "$cd"
  _zone_buildp "$cd/echosrv" "$S/routever/src/srv.rs"
  _zone_buildp "$cd/echosrv2" "$S/routever/src/srv2.rs"
  _zone_buildp "$cd/echocli" "$S/routever/src/cli.rs"
  _zone_buildp "$cd/echocli2" "$S/routever/src/cli2.rs"
  if ! { [ -s "$cd/init" ] && [ -s "$cd/echosrv" ] && [ -s "$cd/echocli2" ]; }; then
    echo "zone_regress :: FAIL (build)"; fail=1; return
  fi
  cp "$cd/echosrv" "$cd/echosrv2" "$cd/echocli" "$cd/echocli2" "$cd/root/bin/"
  printf "x\n" > "$cd/root/placeholder.txt"
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/manifest.bin" \
    "name=srva,zone=a,path=/bin/echosrv,persist=1,provides=echo" \
    "name=srva2,zone=a,path=/bin/echosrv2,persist=1,provides=echo2" \
    "name=clia,zone=a,path=/bin/echocli,persist=0,wants=echo" \
    "name=clib,zone=b,path=/bin/echocli,persist=0,wants=echo" \
    "name=clic,zone=c,path=/bin/echocli2,persist=0,wants=a::echo2" >/dev/null 2>&1
  local img="$W/zone_reg.img"
  _zone_sqwfs "$cd" "$img"
  _zone_cpio "$cd"
  _zone_dtb "$cd"
  local log="$cd/serial.log"; : > "$log"
  _zone_qemu "$log" 240 "" "$cd/boot.cpio" "$DTB" "$img"
  python3 - "$log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
ok = has(0x7174) and has(0x7184) and has(0x7171) and has(0xEF2F)
print("zone_regress: in_zone=%s cross_zone=%s blocked=%s unresolved=%s" % (has(0x7174),has(0x7184),has(0x7171),has(0xEF2F)))
sys.exit(0 if ok else 1)
PY
  if [ $? -eq 0 ]; then echo "zone_regress :: PASS"; else echo "zone_regress :: FAIL"; fail=1; fi
}

# ---------- zone_sub_regress: per-zone manager + subzone + quotas ----------
run_zone_sub_arch() {
  local cd="$W/zone_sub"; mkdir -p "$cd/root/bin" "$cd/root/etc"
  _zone_common_bins "$cd"
  _zone_buildp "$cd/zonemgr" "$S/zonemgr_rs/src/main.rs"
  _zone_buildp "$cd/echosrv2" "$S/routever/src/srv2.rs"
  _zone_buildp "$cd/zonever" "$S/zonever/src/main.rs"
  _zone_buildp "$cd/sleepy" "$S/zonever/src/sleepy.rs"
  _zone_buildp "$cd/subver" "$S/zonever/src/subver.rs"
  if ! { [ -s "$cd/init" ] && [ -s "$cd/zonemgr" ] && [ -s "$cd/zonever" ]; }; then
    echo "zone_sub_regress :: FAIL (build)"; fail=1; return
  fi
  cp "$cd/zonemgr" "$cd/echosrv2" "$cd/zonever" "$cd/sleepy" "$cd/subver" "$cd/netstack" "$cd/root/bin/"
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/zone-a.manifest" \
    "name=srva,path=/bin/echosrv2,persist=1,provides=echo2" \
    "name=ver,path=/bin/zonever,persist=0,wants=echo2,ifaces=subzone-admin,fs-open-send,net-session:9999,blk-data-rw,net-device" >/dev/null 2>&1
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/zone-sub.manifest" \
    "name=subsleepy,path=/bin/sleepy,persist=1" \
    "name=subver,path=/bin/subver,persist=0,ifaces=fs-open-send,net-session:9997" >/dev/null 2>&1
  cp "$cd/zone-a.manifest" "$cd/root/etc/zone-a.manifest"
  cp "$cd/zone-sub.manifest" "$cd/root/etc/zone-sub.manifest"
  mkdir -p "$cd/root/z/a" "$cd/root/z/b" "$cd/root/z/sub"
  printf A > "$cd/root/z/a/inside.txt"
  printf B > "$cd/root/z/b/inside.txt"
  printf A > "$cd/root/z/sub/inside.txt"
  printf T > "$cd/root/top.txt"
  printf "x\n" > "$cd/root/placeholder.txt"
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/manifest.bin" \
    --zone "a,cfg=/etc/zone-a.manifest,manager=zonemgr" \
    "name=netstack,path=/bin/netstack,persist=1,preset=net" \
    "name=zonemgr,path=/bin/zonemgr,persist=1,ifaces=zone-cfg-region,fs-open-send,net-open-send,net-policy-send,blk-data-rw" >/dev/null 2>&1
  local img="$W/zone_sub.img"
  _zone_sqwfs "$cd" "$img"
  _zone_cpio "$cd"
  _zone_dtb "$cd"
  local log="$cd/serial.log"; : > "$log"
  _zone_qemu "$log" 300 "rdi=25520\b" "$cd/boot.cpio" "$DTB" "$img"
  python3 - "$log" <<'PY'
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
denied_priv  = has(0x63B2) and has(0x6396)
quota_ok     = has(0x63B3)
upd_ok       = has(0x63B5) and has(0x6398) and has(0x639A)
mem_ok       = has(0x63B8)
ns_ok        = has(0x63B9) and has(0x63D2) and has(0x63D3) and has(0x63D4)
res_ok       = has(0x63BA) and has(0x63DA)
sc_ok        = has(0x63BB)
argv_ok      = has(0x63BC)
fs_ok        = has(0x63BD)
net_ok       = has(0x63D5)
netq_ok      = has(0x63D6)
sub_iso      = any((v&0xffff)==0x63F0 and ((v>>16)&1)==1 for v in vals)
print("zone_sub: zones=%s cfg_granted=%s mgr_up=%s cfg_ok=%s spawned=%s sub=%s denied=%s quota=%s upd=%s mem=%s ns=%s res=%s sc=%s argv=%s fs=%s net=%s netq=%s sub_iso=%s dyn_ok=%s" %
      (zones_parsed, cfg_granted, mgr_up, cfg_ok, spawned, sub_spawned, denied_priv, quota_ok, upd_ok, mem_ok, ns_ok, res_ok, sc_ok, argv_ok, fs_ok, net_ok, netq_ok, sub_iso, dyn_ok))
ok = zones_parsed and cfg_granted and mgr_up and cfg_ok and spawned and sub_spawned and denied_priv and quota_ok and upd_ok and mem_ok and ns_ok and res_ok and sc_ok and argv_ok and fs_ok and net_ok and netq_ok and sub_iso and dyn_ok
sys.exit(0 if ok else 1)
PY
  if [ $? -eq 0 ]; then echo "zone_sub_regress :: PASS"; else echo "zone_sub_regress :: FAIL"; fail=1; fi
}

# ---------- zone_dyn_regress: dynamic create/destroy ----------
run_zone_dyn_arch() {
  local cd="$W/zone_dyn"; mkdir -p "$cd/root/bin" "$cd/root/etc"
  _zone_common_bins "$cd"
  _zone_buildp "$cd/zoneadm" "$S/zoneadm/src/main.rs"
  _zone_buildp "$cd/zonemgr" "$S/zonemgr_rs/src/main.rs"
  _zone_buildp "$cd/echosrv2" "$S/routever/src/srv2.rs"
  _zone_buildp "$cd/zonever" "$S/zonever/src/main.rs"
  _zone_buildp "$cd/sleepy" "$S/zonever/src/sleepy.rs"
  _zone_buildp "$cd/subver" "$S/zonever/src/subver.rs"
  if ! { [ -s "$cd/init" ] && [ -s "$cd/zoneadm" ] && [ -s "$cd/zonemgr" ]; }; then
    echo "zone_dyn_regress :: FAIL (build)"; fail=1; return
  fi
  cp "$cd/zoneadm" "$cd/zonemgr" "$cd/echosrv2" "$cd/zonever" "$cd/sleepy" "$cd/subver" "$cd/netstack" "$cd/root/bin/"
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/zone-sub.manifest" \
    "name=subsleepy,path=/bin/sleepy,persist=1" \
    "name=subver,path=/bin/subver,persist=0,ifaces=fs-open-send,net-session:9997" >/dev/null 2>&1
  cp "$cd/zone-sub.manifest" "$cd/root/etc/zone-sub.manifest"
  mkdir -p "$cd/root/z/dyn" "$cd/root/z/b" "$cd/root/z/sub"
  printf A > "$cd/root/z/dyn/inside.txt"
  printf B > "$cd/root/z/b/inside.txt"
  printf A > "$cd/root/z/sub/inside.txt"
  printf T > "$cd/root/top.txt"
  printf "x\n" > "$cd/root/placeholder.txt"
  python3 "$EASY_KERNEL/testprog/mkmanifest.py" "$cd/manifest.bin" \
    "name=netstack,path=/bin/netstack,persist=1,preset=net" \
    "name=zoneadm,path=/bin/zoneadm,persist=0,ifaces=zone-admin" >/dev/null 2>&1
  local img="$W/zone_dyn.img"
  _zone_sqwfs "$cd" "$img"
  _zone_cpio "$cd"
  _zone_dtb "$cd"
  local log="$cd/serial.log"; : > "$log"
  _zone_qemu "$log" 360 "rdi=25552\b" "$cd/boot.cpio" "$DTB" "$img"
  python3 - "$log" <<'PY'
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
sub_iso  = any((v&0xffff)==0x63F0 and ((v>>16)&1)==1 for v in vals)
done    = has(0x63D0)
destroyed = first_hi(0xEF64) == 1
print("zone_dyn: created=%s mgr_up=%s cfg_ok=%s spawned=%s sub=%s denied=%s quota=%s upd=%s mem=%s ns=%s res=%s sc=%s argv=%s fs=%s net=%s netq=%s sub_iso=%s dyn_ok=%s done=%s destroyed=%s" %
      (created, mgr_up, cfg_ok, spawned, sub, denied_priv, quota_ok, upd_ok, mem_ok, ns_ok, res_ok, sc_ok, argv_ok, fs_ok, net_ok, netq_ok, sub_iso, dyn_ok, done, destroyed))
ok = created and mgr_up and cfg_ok and spawned and sub and denied_priv and quota_ok and upd_ok and mem_ok and ns_ok and res_ok and sc_ok and argv_ok and fs_ok and net_ok and netq_ok and sub_iso and dyn_ok and done and destroyed
sys.exit(0 if ok else 1)
PY
  if [ $? -eq 0 ]; then echo "zone_dyn_regress :: PASS"; else echo "zone_dyn_regress :: FAIL"; fail=1; fi
}
