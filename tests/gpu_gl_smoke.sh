#!/usr/bin/env bash
# gpu_gl_smoke.sh — virtio-gpu-gl (VIRGL) 3D smoke on QEMU/KVM.
#
# Boots the real kernel + init + platformd + consoled + timerd + virtio-gpud +
# gpuprobe on q35 with `-device virtio-gpu-gl-pci -display egl-headless,gl=on`
# (host OpenGL via virglrenderer) and asserts the 3D path end to end:
#   * virtio-gpud negotiated VIRTIO_GPU_F_VIRGL;
#   * the virgl capset is advertised;
#   * CTX_CREATE creates a real virgl context;
#   * a 3D render-target resource is created + attached + backed by DMA;
#   * a virgl command stream (surface/blend/DSA/rasterizer/framebuffer/
#     viewport/scissor/CLEAR) is submitted and the host-rendered pixels read
#     back equal the clear colour.
#
# Prints GPU_GL_SMOKE_PASS on success.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-gpu-gl}"
TGT=x86_64-unknown-none
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
echo "[gpu-gl] building kernel ($K)"
( cd "$K" && bash build.sh >/dev/null )
echo "[gpu-gl] building services"
( cd "$ROOT" && cargo build --release --offline -p init -p platformd -p consoled -p timerd -p virtio-gpud -p gpuprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd consoled timerd virtio-gpud gpuprobe; do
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
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_gl.ncl" --check "$OUT/elfs" 2>&1 | sed 's/^/[gpu-gl] /'
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_gl.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 --rootfs-service imagefsd "$OUT/elfs" 2>&1 | sed 's/^/[gpu-gl] /'
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f serial.log
qemu-system-x86_64 \
  -machine q35,accel=kvm -cpu host -smp 2 -m 512M -nographic -no-reboot \
  -display egl-headless,gl=on \
  -device virtio-gpu-gl-pci,xres=1024,yres=768 \
  -drive id=hd0,file=disk.img,if=none,format=raw \
  -device virtio-blk-pci,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 &
QPID=\$!
DEADLINE=\$(($(date +%s) + ${QEMU_TIMEOUT:-90}))
while kill -0 \$QPID 2>/dev/null; do
  if grep -aq "GPU_3D_OK" serial.log 2>/dev/null || grep -aq "GPU_3D_FAIL" serial.log 2>/dev/null; then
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
  TAR=/tmp/coreland-gpu-gl.tgz
  tar czf "$TAR" -C "$OUT" .
  kubectl -n "$NS" exec -i "$POD" -- bash -c 'rm -rf /tmp/coreland-gpu-gl && mkdir -p /tmp/coreland-gpu-gl && tar xzf - -C /tmp/coreland-gpu-gl' < "$TAR"
  kubectl -n "$NS" exec "$POD" -- bash -c 'bash /tmp/coreland-gpu-gl/run.sh'
  kubectl -n "$NS" exec "$POD" -- cat /tmp/coreland-gpu-gl/serial.log > "$OUT/serial.log"
else
  bash "$OUT/run.sh"
fi
tr -d '\r' < "$OUT/serial.log" | sed 's/^/[gpu-gl] /' | grep -a 'gpu-gl\]\|\[gpuprobe\]\|\[virtio-gpud\]\|GPU_3D' || true
fail=0
for pat in "virgl 3D negotiated" "[gpuprobe] virgl context created" "[gpuprobe] 3d resource id=" "[gpuprobe] readback pixel=" "GPU_3D_OK"; do
  if tr -d '\r' < "$OUT/serial.log" | grep -aqF "$pat"; then echo "[gpu-gl] ok: $pat"; else echo "[gpu-gl] MISSING: $pat"; fail=1; fi
done
if [ "$fail" = "0" ]; then echo "GPU_GL_SMOKE_PASS"; else echo "GPU_GL_SMOKE_FAIL"; exit 1; fi
