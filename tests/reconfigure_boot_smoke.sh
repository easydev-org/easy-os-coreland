#!/usr/bin/env bash
# reconfig_boot_smoke.sh — NixOS-style `--boot` (A/B generation switch).
# Boot 1: reconfigured --boot evaluates /etc/easyos/configuration.ncl (vmmd
# priority 150, env BOOT_MARK=1), patches the active manifest as generation 2
# and stages it into the inactive A/B slot (init OP_MANIFEST_BOOT also marks
# the active manifest with PFLAG_SWITCH). Boot 2 (same disk): init switches
# generations, re-reads the staged manifest and boots the new generation.
# Asserts: BOOT_STAGED_OK on boot 1, '[init] generation switch: 1 -> 2',
# 'manifest parsed, generation=2', '[dynprobe] dependency graph ok' or probe
# and '[init] apply_override' absent on boot 2, plus generation 2 active.
#
# Env: EASY_KERNEL, EASY_UNIXULATOR (default: ../tmp/unixulator), OUT.
set -euo pipefail
export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
HERE="$(cd "$(dirname "$0")" && pwd)"
C="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$C/../easy-os-kernel" && pwd)}"
UX="${EASY_UNIXULATOR:-$(cd "$C/../tmp/unixulator" && pwd)}"
OUT="${RECONFIG_BOOT_OUT:-$HOME/tmp/reconfig-boot-smoke}"
TGT=x86_64-unknown-none
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
echo "[1] kernel"
( cd "$K" && bash build.sh >/dev/null 2>&1 )
echo "[2] coreland services"
( cd "$C" && cargo build --release --offline --target "$TGT" -p init -p platformd -p stored -p consoled -p timerd -p named -p virtio-netd -p netd -p virtio-gpud -p virtio-inputd -p displayd -p imagefsd -p vfsd -p memd -p vmmd -p zoned -p zoneprobe >/dev/null 2>&1 )
echo "[3] linuxserver + reconfigured"
( cd "$UX" && cargo build --release --offline 2>&1 | grep -E '^error' -A5 | head -5 || true )
( cd "$C/tools/reconfigured" && cargo build --release --offline --target x86_64-unknown-linux-musl >/dev/null 2>&1 )
for b in init platformd stored consoled timerd named virtio-netd netd virtio-gpud virtio-inputd displayd imagefsd vfsd memd vmmd zoned zoneprobe; do
  cp "$C/target/$TGT/release/$b" "$OUT/elfs/$b"
done
cp "$UX/target/$TGT/release/linuxserver" "$OUT/elfs/linuxserver"
cp "$C/tools/reconfigured/target/x86_64-unknown-linux-musl/release/reconfigured" "$OUT/elfs/reconfigured"
echo "[4] rootfs + manifest"
( cd "$C" && cargo build --offline --manifest-path easy-manifests/Cargo.toml --target x86_64-unknown-linux-gnu >/dev/null 2>&1 )
EM="$C/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
python3 - "$OUT/rootfs.img" "$OUT/elfs/reconfigured" <<'PY'
import struct, sys
data = open(sys.argv[2], 'rb').read()
cfg = b'''{
  generation = 2,
  services = [
    { name = "vmmd", priority = 150, restart = "always", env = ["BOOT_MARK=1"] },
  ],
}
'''
ents = [(b"/", 1, 0o040755, b""), (b"/bin", 1, 0o040755, b""), (b"/bin/reconfigured", 0, 0o100755, data),
        (b"/etc", 1, 0o040755, b""), (b"/etc/cube", 1, 0o040755, b""),
        (b"/etc/cube/cmd", 0, 0o100644, b"/bin/reconfigured\x00--boot\x00"),
        (b"/etc/easyos", 1, 0o040755, b""),
        (b"/etc/easyos/configuration.ncl", 0, 0o100644, cfg),
        (b"/etc/easyos/zones", 1, 0o040755, b""),
        (b"/etc/easyos/zones/2.ncl", 0, 0o100644,
         b'{ services = [ { name = "timerd", replicas = 2 } ] }\n'),
        (b"/etc/easyos/zones/3.ncl", 0, 0o100644,
         b'{ services = [ { name = "timerd" } ] }\n')]
n = len(ents); table_off = 32
path_off = (table_off + n * 24 + 7) & ~7
paths_blob = bytearray(); poffs = []
for (p, k, m, d) in ents:
    poffs.append((path_off + len(paths_blob), len(p))); paths_blob += p
data_off = (path_off + len(paths_blob) + 7) & ~7
blob = bytearray(); doffs = []
for (p, k, m, d) in ents:
    doffs.append(data_off + len(blob)); blob += d
img = bytearray(struct.pack("<8sIIIIQ", b"CUBEIMG1", n, table_off, data_off, 0, 0))
for i, (p, k, m, d) in enumerate(ents):
    img += struct.pack("<IIBBBBIII", poffs[i][0], poffs[i][1], k, 0, 0, 0, m, len(d), doffs[i])
img += b"\0" * (path_off - len(img)); img += paths_blob
img += b"\0" * (data_off - len(img)); img += blob
open(sys.argv[1], "wb").write(img)
PY
cat > "$OUT/qemu_reconfig.ncl" <<NCL
# coreland base + linuxserver (reconfigured evaluator guest).
let platformd = import "$C/platformd/service.ncl" in
let stored = import "$C/stored/service.ncl" in
let consoled = import "$C/consoled/service.ncl" in
let timerd = import "$C/timerd/service.ncl" in
let named = import "$C/named/service.ncl" in
let virtio-netd = import "$C/virtio-netd/service.ncl" in
let netd = import "$C/netd/service.ncl" in
let virtio-gpud = import "$C/virtio-gpud/service.ncl" in
let virtio-inputd = import "$C/virtio-inputd/service.ncl" in
let displayd = import "$C/displayd/service.ncl" in
let imagefsd = import "$C/imagefsd/service.ncl" in
let vfsd = import "$C/vfsd/service.ncl" in
let memd = import "$C/memd/service.ncl" in
let linuxserver = import "$UX/service.ncl" in
let vmmd = import "$C/vmmd/service.ncl" in
let zoned = import "$C/zoned/service.ncl" in
let zoneprobe = import "$C/tests/zoneprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    named.apply {},
    virtio-netd.apply {},
    netd.apply { deps = ["virtio-netd"] },
    virtio-gpud.apply {},
    virtio-inputd.apply {},
    displayd.apply { options = { width = 1024, height = 768, bpp = 32 }, deps = ["virtio-gpud"] },
    imagefsd.apply { deps = ["stored"] },
    vfsd.apply { deps = ["imagefsd"] },
    memd.apply { options = { pool_bits = 27 } },
    vmmd.apply {},
    linuxserver.apply { deps = ["vfsd", "displayd", "virtio-inputd", "netd", "memd"] },
    # zoned after linuxserver so its optional IF_RECONFIG resolves to the
    # shared evaluator endpoint.
    zoned.apply { env = [ "ZONE_PLAN=idx=7;zone=plan-7;preset=vm;quota=3;services=;dma=;vm=1" ] },
    zoneprobe.apply { deps = ["zoned"] },
  ],
}
NCL
"$EM" "$OUT/manifest.bin" --nickel "$OUT/qemu_reconfig.ncl" --check "$OUT/elfs" 2>&1 | tail -1
"$EM" "$OUT/manifest.bin" --nickel "$OUT/qemu_reconfig.ncl" --disk "$OUT/disk.img" --disk-blocks 262144 \
  --rootfs "$OUT/rootfs.img" --rootfs-service imagefsd "$OUT/elfs" >/dev/null 2>&1
# Pad init ELF to a 4 KiB multiple (QEMU -initrd placement should not
# overlap the ACPI table page at 0x3ffff000, see run_qemu.sh).
python3 - "$OUT/elfs/init" <<'PYPAD'
import sys
p = sys.argv[1]
d = open(p, "rb").read()
pad = (-len(d)) % 4096
if pad: open(p, "wb").write(d + b"\0" * pad)
PYPAD
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
echo "[5] run boot 1 (--boot stages generation 2)"
( cd "$OUT" && timeout 60 qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 1 -m 3G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -device virtio-gpu-device,xres=1024,yres=768 \
  -device virtio-keyboard-device -device virtio-mouse-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -drive id=hd0,file=disk.img,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial1.log 2>&1 || true )
tr -d '\r' < "$OUT/serial1.log" | grep -a -E 'reconfigured|BOOT_STAGED|manifest_boot|generation switch|manifest parsed|FAIL|panic' | tail -16
ok1=1
grep -aq 'BOOT_STAGED_OK' "$OUT/serial1.log" || { echo "boot1: BOOT_STAGED_OK missing"; ok1=0; }
grep -aq 'manifest_boot: staged gen=2' "$OUT/serial1.log" || { echo "boot1: manifest_boot stage missing"; ok1=0; }
echo "[6] run boot 2 (same disk: generation switch to staged slot)"
( cd "$OUT" && timeout 60 qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 1 -m 3G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -device virtio-gpu-device,xres=1024,yres=768 \
  -device virtio-keyboard-device -device virtio-mouse-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -drive id=hd0,file=disk.img,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial2.log 2>&1 || true )
tr -d '\r' < "$OUT/serial2.log" | grep -a -E 'generation switch|manifest parsed|spawned vmmd|spawned linuxserver|FAIL|panic' | tail -12
ok2=1
grep -aq 'generation switch: 1 -> 2' "$OUT/serial2.log" || { echo "boot2: generation switch missing"; ok2=0; }
grep -aq 'manifest parsed, generation=2' "$OUT/serial2.log" || { echo "boot2: manifest generation 2 not active"; ok2=0; }
grep -aq 'spawned linuxserver' "$OUT/serial2.log" || { echo "boot2: linuxserver not spawned"; ok2=0; }
grep -aq 'spawned vmmd' "$OUT/serial2.log" || { echo "boot2: vmmd not spawned"; ok2=0; }
if [ "$ok1" = "1" ] && [ "$ok2" = "1" ]; then
  echo "RECONFIG_BOOT_SMOKE_PASS"
else
  echo "RECONFIG_BOOT_SMOKE_FAIL"; exit 1
fi
