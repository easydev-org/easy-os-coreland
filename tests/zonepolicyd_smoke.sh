#!/usr/bin/env bash
# zonepolicyd_smoke.sh — resident zone-policy reconcile daemon QEMU smoke (P1).
# Boots platformd + timerd + zoned + zonepolicyd (ZONEPOLICY desired=2,
# max_restarts=1, quota=2). zonepolicyd spawns 2 timerd replicas via zoned,
# logs ZONEPOLICYD_OK; the smoke then checks the daemon reports running=2.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-zonepolicyd}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p platformd -p timerd -p zoned -p zonepolicyd --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd timerd zoned zonepolicyd; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_zonepolicyd.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_zonepolicyd.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 "$OUT/elfs" >/dev/null 2>&1
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
cat > "$OUT/run.sh" <<'RUN'
#!/usr/bin/env bash
cd $(dirname $0)
rm -f serial.log
timeout 40 qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 1 -m 512M -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file=disk.img,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1
RUN
chmod +x "$OUT/run.sh"
bash "$OUT/run.sh" || true
if grep -aq "ZONEPOLICYD_OK" "$OUT/serial.log" \
   && grep -aq "\[zonepolicyd\] live=2" "$OUT/serial.log" \
   && grep -aq "\[zonepolicyd\] unhealthy=0" "$OUT/serial.log"; then
  echo "ZONEPOLICYD_SMOKE_PASS"; exit 0
fi
grep -a "\[zonepolicyd\]\|\[init\]\|ZONEPOLICYD" "$OUT/serial.log" | tail -20 || true
echo "ZONEPOLICYD_SMOKE_FAIL"; exit 1
