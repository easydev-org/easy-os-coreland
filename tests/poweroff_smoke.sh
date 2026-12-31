#!/usr/bin/env bash
# poweroff_smoke.sh — P6.23: QEMU OP_POWER_OFF smoke (ACPI S5 via platformd).
#
# Boots the microvm system; the `poweroff` probe asks platformd for OP_POWER_OFF
# (ACPI hw-reduced GED SLP_TYP|SLP_EN). On success QEMU exits by itself
# (ACPI powerdown) and the serial log shows S5_SMOKE_SENT and no failure.
# Prints POWEROFF_SMOKE_PASS / POWEROFF_SMOKE_FAIL.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-/tmp/coreland-poweroff}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p platformd -p consoled -p timerd -p poweroff --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd consoled timerd poweroff; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_poweroff.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_poweroff.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 "$OUT/elfs" >/dev/null 2>&1
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
cat > "$OUT/run.sh" <<'RUN'
#!/usr/bin/env bash
cd $(dirname $0)
rm -f serial.log
timeout 40 qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 1 -m 1G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file=disk.img,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1
RUN
chmod +x "$OUT/run.sh"
T0=$(date +%s)
bash "$OUT/run.sh" || true
T1=$(date +%s)
# Success: the probe asked platformd for ACPI S5, the GED write took effect and
# QEMU powered off by itself well before the timeout, with no failure print.
if grep -aq "S5_SMOKE_SENT" "$OUT/serial.log" && ! grep -aq "POWEROFF_FAIL" "$OUT/serial.log" && [ $((T1 - T0)) -lt 25 ]; then
  echo "POWEROFF_SMOKE_PASS (qemu exited in $((T1 - T0))s)"; exit 0
fi
grep -a "\[poweroff\]\|\[platformd\]\|\[init\]\|POWEROFF" "$OUT/serial.log" | tail -20 || true
echo "POWEROFF_SMOKE_FAIL"; exit 1
