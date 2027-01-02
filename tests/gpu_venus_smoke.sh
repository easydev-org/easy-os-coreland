#!/usr/bin/env bash
# gpu_venus_smoke.sh — virtio-gpu Venus (Vulkan) smoke on QEMU/KVM.
#
# Boots the real kernel + init + platformd + consoled + timerd + virtio-gpud +
# venusprobe on q35 with
#   -device virtio-gpu-gl-pci,venus=on,blob=on,hostmem=32768
#   -display egl-headless,gl=on
# (host Vulkan via virglrenderer's render server) and asserts the Venus path:
#   * virtio-gpud negotiated VIRTIO_GPU_F_VIRGL + RESOURCE_BLOB + CONTEXT_INIT
#     and mapped the hostmem BAR4;
#   * the Venus capset (id 4) is advertised (GET_CAPSET_INFO);
#   * CTX_CREATE with context_init = VENUS(4) creates a Venus context;
#   * a HOST3D mappable blob is created + mapped into BAR4 (MAP_BLOB), the
#     command stream is written through the BAR;
#   * a Venus command stream (vkEnumerateInstanceVersion, vkCreateInstance,
#     vkEnumeratePhysicalDevices) is executed through
#     vkSetReplyCommandStreamMESA + vkExecuteCommandStreamsMESA and the host
#     replies (instance version >= 1.1, VK_SUCCESS + instance id, >=1 physical
#     device) are read back through the BAR4 mapping.
#
# Prints GPU_VENUS_SMOKE_PASS on success.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-gpu-venus}"
TGT=x86_64-unknown-none
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
echo "[gpu-venus] building kernel ($K)"
( cd "$K" && bash build.sh >/dev/null )
echo "[gpu-venus] building services"
( cd "$ROOT" && cargo build --release --offline -p init -p platformd -p consoled -p timerd -p virtio-gpud -p venusprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd consoled timerd virtio-gpud venusprobe; do
  cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"
done
python3 - "$OUT/elfs/init" <<'PYPAD'
import sys
p = sys.argv[1]
d = open(p, "rb").read()
pad = (-len(d)) % 4096
if pad: open(p, "wb").write(d + b"\0" * pad)
PYPAD
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_venus.ncl" --check "$OUT/elfs" 2>&1 | sed 's/^/[gpu-venus] /'
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_venus.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 --rootfs-service imagefsd "$OUT/elfs" 2>&1 | sed 's/^/[gpu-venus] /'
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f serial.log
qemu-system-x86_64 \
  -machine q35,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot \
  -display egl-headless,gl=on \
  -device virtio-gpu-gl-pci,venus=on,blob=on,hostmem=32768,xres=1024,yres=768 \
  -drive id=hd0,file=disk.img,if=none,format=raw \
  -device virtio-blk-pci,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 &
QPID=\$!
DEADLINE=\$(($(date +%s) + ${QEMU_TIMEOUT:-90}))
while kill -0 \$QPID 2>/dev/null; do
  if grep -aq "VENUS_OK" serial.log 2>/dev/null || grep -aq "VENUS_FAIL" serial.log 2>/dev/null; then
    sleep 1
    break
  fi
  if [ \$(date +%s) -ge \$DEADLINE ]; then break; fi
  sleep 0.2
done
kill \$QPID 2>/dev/null || true
wait \$QPID 2>/dev/null || true
RUN
chmod +x "$OUT/run.sh"
if [ -n "${KVM_HOST:-}" ]; then
  NS="$(echo "$KVM_HOST" | cut -d: -f2)"; POD="$(echo "$KVM_HOST" | cut -d: -f3)"
  TAR=/tmp/coreland-gpu-venus.tgz
  tar czf "$TAR" -C "$OUT" .
  kubectl -n "$NS" exec -i "$POD" -- bash -c 'rm -rf /tmp/coreland-gpu-venus && mkdir -p /tmp/coreland-gpu-venus && tar xzf - -C /tmp/coreland-gpu-venus' < "$TAR"
  kubectl -n "$NS" exec "$POD" -- bash -c 'bash /tmp/coreland-gpu-venus/run.sh'
  kubectl -n "$NS" exec "$POD" -- cat /tmp/coreland-gpu-venus/serial.log > "$OUT/serial.log"
else
  bash "$OUT/run.sh"
fi
tr -d '\r' < "$OUT/serial.log" | sed 's/^/[gpu-venus] /' | grep -a 'gpu-venus\]\|\[venusprobe\]\|\[virtio-gpud\]\|VENUS_' || true
fail=0
for pat in "virgl 3D negotiated" "[venusprobe] venus capset id=" "[venusprobe] venus context created" "[venusprobe] venus streams submitted" "[venusprobe] instance version=" "VENUS_OK"; do
  if tr -d '\r' < "$OUT/serial.log" | grep -aqF "$pat"; then echo "[gpu-venus] ok: $pat"; else echo "[gpu-venus] MISSING: $pat"; fail=1; fi
done
if [ "$fail" = "0" ]; then echo "GPU_VENUS_SMOKE_PASS"; else echo "GPU_VENUS_SMOKE_FAIL"; exit 1; fi
