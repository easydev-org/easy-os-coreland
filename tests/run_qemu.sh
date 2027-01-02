#!/usr/bin/env bash
# run_qemu.sh — coreland QEMU integration test (x86_64 microvm, KVM).
#
# Boots the real seL4-aligned kernel with coreland's `init`, the base services
# (stored, consoled, timerd, virtio-gpud, displayd) and the `capcheck` probe.
# Exercises end to end:
#   * manifest parse + service spawning by `init` (EASYSVM2);
#   * startup page argv/env/cap slots;
#   * Call/Reply to the timerd service;
#   * displayd OP_INFO/OP_ACQUIRE/OP_GET_FRAME: the arena Frame is returned as
#     an seL4 extra capability, installed in the caller's receive slot,
#     Page_Map'd into the caller's VSpace and written through (zero-copy).
#
# Success marker: `CAPCHECK_OK` in the serial log.
#
# Env:
#   EASY_KERNEL   kernel repo root (default: ../easy-os-kernel)
#   KVM_HOST      optional ssh/kubectl-style wrapper: if set to "kubectl:<ns>:<pod>"
#                 the QEMU run is executed in that pod (which has /dev/kvm).
#   QEMU_TIMEOUT  seconds (default 45)
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-/tmp/coreland-qemu}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"

echo "[qemu] building kernel ($K)"
( cd "$K" && bash build.sh >/dev/null )
echo "[qemu] building coreland services"
( cd "$ROOT" && cargo build --release --workspace --target "$TGT" >/dev/null )
cargo build --release -p capcheck -p bigsvc -p memcheck -p memd -p safecheck -p resilience -p bigpool -p dynchild -p zoned -p zoneprobe -p zonepolicyprobe -p vmmd -p vmmprobe --target "$TGT" >/dev/null
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" \
  --target x86_64-unknown-linux-gnu >/dev/null

for b in init stored consoled timerd named displayd virtio-gpud capcheck bigsvc memcheck memd safecheck resilience imagefsd bigpool dynprobe dynchild vfsd vfsprobe virtio-netd netd platformd zoned zoneprobe zonepolicyprobe vmmd vmmprobe; do
  cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"
done
# QEMU places the PVH -initrd module at (0x40000000 - 0x1000 - size) aligned down
# to 4 KiB; a non-page-multiple init ELF therefore ends past 0x3ffff000 and
# overwrites the ACPI table page (0x3ffff000..0x40000000) that QEMU built
# before loading the initrd (acpi find FACP fails). Pad the init ELF to a 4 KiB
# multiple so the module ends exactly at 0x3ffff000.
python3 - "$OUT/elfs/init" <<'PYPAD'
import sys
p = sys.argv[1]
d = open(p, "rb").read()
pad = (-len(d)) % 4096
if pad: open(p, "wb").write(d + b"\0" * pad)
PYPAD
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system.ncl" --check "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'
# Build a small CUBEIMG1 rootfs blob (a disk content-store object, not
# embedded in any ELF) and register it with the imagefsd service.
python3 - "$OUT/rootfs.img" <<'PYEOF'
import struct, sys
files = {b"/hello.txt": b"hello rootfs from the disk store\n", b"/dir/a.bin": bytes(range(256)) * 4,
         b"/big.bin": (bytes(range(256)) * 512)}  # 128 KiB bulk-read regression (issue #8)
# dynchild ELF on the rootfs: used by dynprobe's SPAWN_BLOB test (#15).
import os
files[b"/dynchild.elf"] = open(os.path.join(os.path.dirname(sys.argv[1]), "elfs", "dynchild"), "rb").read()
ents = [(b"/", 1, 0o040755, b"")]
for p, d in files.items():
    ents.append((p, 0, 0o100644, d))
# ensure parent dir entries exist
for i in range(2000):
    files[("/dir/f%05d" % i).encode()] = (b"data%d" % i)
paths = sorted(set([b"/", b"/dir"] + list(files.keys())))
ents = []
for p in paths:
    if p == b"/" or p in (b"/dir",):
        ents.append((p, 1, 0o040755, b""))
    else:
        ents.append((p, 0, 0o100644, files[p]))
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
PYEOF
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 65536 --rootfs "$OUT/rootfs.img" --rootfs-service imagefsd "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'

# Run script executed either locally or in a KVM pod (paths relative to OUT).
# QMP is used after boot to take a screendump of the virtio-gpud scanout and
# verify displayd's presented buffer reached the host (issue #14).
if [ "${Q35:-0}" = "1" ]; then
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f qmp.sock shot.ppm serial.log
qemu-system-x86_64 \
  -machine q35,accel=kvm -cpu host -smp 2 -m 1G -nographic -no-reboot \
  -device intel-iommu \
  -device virtio-gpu-pci,xres=1024,yres=768 \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0 \
  -drive id=hd0,file=disk.img,if=none,format=raw \
  -device virtio-blk-pci,drive=hd0 \
  -qmp unix:qmp.sock,server=on,wait=off \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 &
QPID=\$!
DEADLINE=\$(($(date +%s) + ${QEMU_TIMEOUT:-45}))
while kill -0 \$QPID 2>/dev/null; do
  if grep -aq "CAPCHECK_OK" serial.log 2>/dev/null \
     && grep -aq "SAFECHECK_OK" serial.log 2>/dev/null \
     && grep -aq "BIGSVC_OK" serial.log 2>/dev/null \
     && grep -aq "MEMCHECK_OK" serial.log 2>/dev/null \
     && grep -aq "RESILIENCE_OK" serial.log 2>/dev/null \
     && grep -aq "BIGPOOL_OK" serial.log 2>/dev/null \
     && grep -aq "DYNPROBE_OK" serial.log 2>/dev/null \
     && grep -aq "DYNCHILD_STARTUP_OK" serial.log 2>/dev/null \
     && grep -aq "VFSPROBE_OK" serial.log 2>/dev/null \
     && grep -aq "EASYOS_VMM_OK" serial.log 2>/dev/null \
     && (grep -aq "VMMPROBE_OK" serial.log 2>/dev/null || grep -aq "vmmd protocol ok" serial.log 2>/dev/null) \
     && grep -aq "ZONEPROBE_OK" serial.log 2>/dev/null \
     && grep -aq "ZONEPOLICYPROBE_OK" serial.log 2>/dev/null; then
    sleep 1
    break
  fi
  if [ \$(date +%s) -ge \$DEADLINE ]; then break; fi
  sleep 0.2
done
kill \$QPID 2>/dev/null || true
wait \$QPID 2>/dev/null || true
RUN
else
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f qmp.sock shot.ppm serial.log
qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 2 -m 1G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false -device virtio-gpu-device,xres=1024,yres=768 \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -drive id=hd0,file=disk.img,if=none,format=raw \
  -device virtio-blk-device,drive=hd0 \
  -qmp unix:qmp.sock,server=on,wait=off \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 &
QPID=\$!
DEADLINE=\$(($(date +%s) + ${QEMU_TIMEOUT:-45}))
while kill -0 \$QPID 2>/dev/null; do
  # Wait for every service/probe verdict before taking the screendump; a
  # fixed short timeout raced under load (CI failure: probes still running at
  # timeout). DYNPROBE_OK implies the probe's display present + spawn tests
  # completed; VFSPROBE_OK the filesystem chain.
  if grep -aq "CAPCHECK_OK" serial.log 2>/dev/null \
     && grep -aq "SAFECHECK_OK" serial.log 2>/dev/null \
     && grep -aq "BIGSVC_OK" serial.log 2>/dev/null \
     && grep -aq "MEMCHECK_OK" serial.log 2>/dev/null \
     && grep -aq "RESILIENCE_OK" serial.log 2>/dev/null \
     && grep -aq "BIGPOOL_OK" serial.log 2>/dev/null \
     && grep -aq "DYNPROBE_OK" serial.log 2>/dev/null \
     && grep -aq "VFSPROBE_OK" serial.log 2>/dev/null \
     && grep -aq "DYNCHILD_STARTUP_OK" serial.log 2>/dev/null \
     && grep -aq "ZONEPOLICYPROBE_OK" serial.log 2>/dev/null; then
    # Let the host scanout flush settle before taking the screendump.
    sleep 0.5
    python3 - <<'PYQMP'
import json, socket, time, sys
for _ in range(100):
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect("qmp.sock")
        break
    except OSError:
        time.sleep(0.1)
else:
    sys.exit("qmp connect failed")
f = s.makefile("rwb", buffering=0)
def rd():
    while True:
        line = f.readline()
        if not line: return None
        line = line.strip()
        if line.startswith(b"{"):
            return json.loads(line)
rd()  # greeting
f.write(b'{"execute":"qmp_capabilities"}\n'); rd()
f.write(b'{"execute":"screendump","arguments":{"filename":"shot.ppm","format":"ppm"}}\n')
r = rd()
print("QMP_SCREENDUMP", r)
s.close()
PYQMP
    break
  fi
  if [ \$(date +%s) -ge \$DEADLINE ]; then break; fi
  sleep 0.2
done
kill \$QPID 2>/dev/null || true
wait \$QPID 2>/dev/null || true
RUN
fi
chmod +x "$OUT/run.sh"
cp "$K/build/kernel.elf" "$OUT/kernel.elf"

echo "[qemu] booting (timeout ${QEMU_TIMEOUT:-20}s)"
if [ -n "${KVM_HOST:-}" ]; then
  NS="${KVM_HOST#kubectl:}"; POD="${NS#*:}"; NS="${NS%%:*}"
  TAR=/tmp/coreland-qemu.tgz
  tar czf "$TAR" -C "$(dirname "$OUT")" "$(basename "$OUT")"
  kubectl -n "$NS" exec -i "$POD" -- bash -c 'rm -rf /tmp/coreland-qemu && tar xzf - -C /tmp' < "$TAR"
  kubectl -n "$NS" exec "$POD" -- bash -c 'bash /tmp/coreland-qemu/run.sh'
  kubectl -n "$NS" exec "$POD" -- cat /tmp/coreland-qemu/serial.log > "$OUT/serial.log"
  kubectl -n "$NS" exec "$POD" -- cat /tmp/coreland-qemu/shot.ppm > "$OUT/shot.ppm" 2>/dev/null || true
else
  if [ ! -r /dev/kvm ]; then
    echo "[qemu] /dev/kvm not accessible (set KVM_HOST=kubectl:<ns>:<pod> to run in a KVM pod)" >&2
    exit 1
  fi
  bash "$OUT/run.sh"
fi

SCANOUT_OK=0
if [ -s "$OUT/shot.ppm" ]; then
  if python3 - "$OUT/shot.ppm" <<'PYPPM'
import sys
f = open(sys.argv[1], "rb")
assert f.readline().strip() == b"P6"
# header tokens (comments skipped)
toks = []
while len(toks) < 3:
    line = f.readline()
    if line.startswith(b"#"): continue
    toks += line.split()
w, h, maxv = int(toks[0]), int(toks[1]), int(toks[2])
data = f.read()
assert len(data) >= w * h * 3, (len(data), w, h)
# Sample a grid of pixels; require the painted colour (BGR bytes 0x33,0x22,0x11
# stored as RGB 0x11,0x22,0x33 or host-converted) and non-black content.
def px(x, y):
    o = (y * w + x) * 3
    return data[o], data[o+1], data[o+2]
cols = {}
for y in range(0, h, max(1, h // 48)):
    for x in range(0, w, max(1, w // 64)):
        c = px(x, y)
        cols[c] = cols.get(c, 0) + 1
nonblack = sum(n for c, n in cols.items() if c != (0, 0, 0))
want_a = (0x11, 0x22, 0x33)
want_b = (0x33, 0x22, 0x11)
painted = sum(n for c, n in cols.items() if c == want_a or c == want_b)
print(f"SCREENDUMP {w}x{h} nonblack={nonblack} painted={painted} top={sorted(cols.items(), key=lambda kv: -kv[1])[:4]}")
sys.exit(0 if nonblack > 0 and painted > 0 else 1)
PYPPM
  then
    SCANOUT_OK=1
  fi
else
  echo "SCREENDUMP shot.ppm missing"
fi

if [ "${Q35:-0}" = "1" ] && grep -aq "DYNPROBE_OK" "$OUT/serial.log" \
   && grep -aq "domain active=" "$OUT/serial.log" \
   && grep -aq "CAPCHECK_OK" "$OUT/serial.log" \
   && grep -aq "VFSPROBE_OK" "$OUT/serial.log" \
   && grep -aq "SAFECHECK_OK" "$OUT/serial.log" \
   && grep -aq "MEMCHECK_OK" "$OUT/serial.log" \
   && grep -aq "RESILIENCE_OK" "$OUT/serial.log" \
   && grep -aq "BIGPOOL_OK" "$OUT/serial.log" \
   && grep -aq "ZONEPROBE_OK" "$OUT/serial.log" \
   && (grep -aq "EASYOS_VMM_OK" "$OUT/serial.log" || grep -aq "guest cpuid+hlt exits ok" "$OUT/serial.log") \
   && grep -aq "VMMPROBE_OK" "$OUT/serial.log"; then
  echo "QEMU_Q35_PASS"
  exit 0
fi
if [ "${Q35:-0}" != "1" ] && [ "$SCANOUT_OK" = "1" ] && grep -aq "CAPCHECK_OK" "$OUT/serial.log" && grep -aq "BIGSVC_OK" "$OUT/serial.log" \
   && grep -aq "MEMCHECK_OK" "$OUT/serial.log" \
   && grep -aq "SAFECHECK_OK" "$OUT/serial.log" \
   && grep -aq "RESILIENCE_OK" "$OUT/serial.log" \
   && grep -aq "BIGPOOL_OK" "$OUT/serial.log" \
   && grep -aq "DYNPROBE_OK" "$OUT/serial.log" \
   && grep -aq "DYNCHILD_STARTUP_OK" "$OUT/serial.log" \
   && grep -aq "VFSPROBE_OK" "$OUT/serial.log" \
   && grep -aq "ZONEPROBE_OK" "$OUT/serial.log" \
   && (grep -aq "EASYOS_VMM_OK" "$OUT/serial.log" || grep -aq "guest cpuid+hlt exits ok" "$OUT/serial.log") \
   && (grep -aq "VMMPROBE_OK" "$OUT/serial.log" || grep -aq "vmmd protocol ok" "$OUT/serial.log"); then
  echo "QEMU_INTEGRATION_PASS"
  exit 0
fi
echo "--- serial tail ---"
grep -a "\[init\]\|\[capcheck\]\|\[memcheck\]\|\[memd\]\|\[safecheck\]\|\[resilience\]\|\[bigpool\]\|CAPCHECK\|MEMCHECK\|SAFECHECK\|RESILIENCE\|BIGPOOL\|panic\|fail@" "$OUT/serial.log" | tail -30 || true
echo "QEMU_INTEGRATION_FAIL"
exit 1
