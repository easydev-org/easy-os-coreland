#!/usr/bin/env bash
# no_vmm_smoke.sh — issue #27: zoned boots without vmmd in the manifest.
# The optional IF_VMM requirement must resolve to a null cap (not a manifest
# error), zoned starts and zoneprobe passes its zone-ctl/admin checks.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-no-vmm}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p platformd -p timerd -p zoned -p zoneprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd timerd zoned zoneprobe; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_no_vmm.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_no_vmm.ncl" \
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
if grep -aq "ZONEPROBE_OK" "$OUT/serial.log" && ! grep -aq "ZONEPROBE_FAIL" "$OUT/serial.log" \
   && grep -aq "\[init\] spawned zoned" "$OUT/serial.log"; then
  echo "NO_VMM_SMOKE_PASS"; exit 0
fi
grep -a "\[zoneprobe\]\|\[zoned\]\|\[init\]\|ZONEPROBE" "$OUT/serial.log" | tail -20 || true
echo "NO_VMM_SMOKE_FAIL"; exit 1
