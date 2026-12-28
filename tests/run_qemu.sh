#!/usr/bin/env bash
# run_qemu.sh — coreland QEMU integration test (x86_64 microvm, KVM).
#
# Boots the real seL4-aligned kernel with coreland's `init`, the base services
# (store, console, timer, virtio-gpu, displayd) and the `capcheck` probe.
# Exercises end to end:
#   * manifest parse + service spawning by `init` (EASYSVM2);
#   * startup page argv/env/cap slots;
#   * Call/Reply to the timer service;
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
cargo build --release -p capcheck -p bigsvc -p memcheck -p memmgr -p safecheck -p resilience -p bigpool --target "$TGT" >/dev/null
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" \
  --target x86_64-unknown-linux-gnu >/dev/null

for b in init store console timer displayd virtio-gpu capcheck bigsvc memcheck memmgr safecheck resilience fs-image bigpool; do
  cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"
done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system.ncl" --check "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'
# Build a small CUBEIMG1 rootfs blob (a disk content-store object, not
# embedded in any ELF) and register it with the fs-image service.
python3 - "$OUT/rootfs.img" <<'PYEOF'
import struct, sys
files = {b"/hello.txt": b"hello rootfs from the disk store\n", b"/dir/a.bin": bytes(range(256)) * 4,
         b"/big.bin": (bytes(range(256)) * 512)}  # 128 KiB bulk-read regression (issue #8)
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
  --disk "$OUT/disk.img" --disk-blocks 65536 --rootfs "$OUT/rootfs.img" --rootfs-service fs-image "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'

# Run script executed either locally or in a KVM pod (paths relative to OUT).
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
timeout ${QEMU_TIMEOUT:-45} qemu-system-x86_64 \
  -machine microvm,accel=kvm -cpu host -smp 2 -m 1G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false -device virtio-gpu-device \
  -drive id=hd0,file=disk.img,if=none,format=raw \
  -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 || true
RUN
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
else
  if [ ! -r /dev/kvm ]; then
    echo "[qemu] /dev/kvm not accessible (set KVM_HOST=kubectl:<ns>:<pod> to run in a KVM pod)" >&2
    exit 1
  fi
  bash "$OUT/run.sh"
fi

if grep -aq "CAPCHECK_OK" "$OUT/serial.log" && grep -aq "BIGSVC_OK" "$OUT/serial.log" \
   && grep -aq "MEMCHECK_OK" "$OUT/serial.log" \
   && grep -aq "SAFECHECK_OK" "$OUT/serial.log" \
   && grep -aq "RESILIENCE_OK" "$OUT/serial.log" \
   && grep -aq "BIGPOOL_OK" "$OUT/serial.log"; then
  echo "QEMU_INTEGRATION_PASS"
  exit 0
fi
echo "--- serial tail ---"
grep -a "\[init\]\|\[capcheck\]\|\[memcheck\]\|\[memmgr\]\|\[safecheck\]\|\[resilience\]\|\[bigpool\]\|CAPCHECK\|MEMCHECK\|SAFECHECK\|RESILIENCE\|BIGPOOL\|panic\|fail@" "$OUT/serial.log" | tail -30 || true
echo "QEMU_INTEGRATION_FAIL"
exit 1
