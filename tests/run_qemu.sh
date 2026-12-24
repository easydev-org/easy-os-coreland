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
#   QEMU_TIMEOUT  seconds (default 20)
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
cargo build --release -p capcheck --target "$TGT" >/dev/null
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" \
  --target x86_64-unknown-linux-gnu >/dev/null

for b in init store console timer displayd virtio-gpu capcheck; do
  cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"
done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system.ncl" --check "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system.ncl" "$OUT/elfs" \
  2>&1 | sed 's/^/[qemu] /'
SIZE=$(stat -c%s "$OUT/manifest.bin")
HEX=$(printf '0x%x' "$SIZE")
PAYLOAD="easyos_payload=0x10000000:$HEX"

# Run script executed either locally or in a KVM pod (paths relative to OUT).
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
timeout ${QEMU_TIMEOUT:-20} qemu-system-x86_64 \
  -machine microvm,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false -device virtio-gpu-device \
  -append '$PAYLOAD' \
  -device loader,file=manifest.bin,addr=0x10000000,force-raw=on \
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

if grep -aq "CAPCHECK_OK" "$OUT/serial.log"; then
  echo "QEMU_INTEGRATION_PASS"
  exit 0
fi
echo "--- serial tail ---"
grep -a "\[init\]\|\[capcheck\]\|CAPCHECK\|panic\|fail@" "$OUT/serial.log" | tail -20 || true
echo "QEMU_INTEGRATION_FAIL"
exit 1
