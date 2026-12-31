#!/usr/bin/env bash
# persist_smoke.sh — overlay persistence smoke (P1 §10.2).
# Boots minixfsd + vfsd + persistprobe: the probe writes /note.txt in the
# overlay, OP_SYNC_OVERLAY persists it to the minixfsd lower (/upper.img),
# then OP_RESTORE_OVERLAY replays it and reads /note.txt back.
# Success: PERSISTPROBE_OK.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-/tmp/coreland-persist}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p consoled -p minixfsd -p vfsd -p persistprobe -p virtio-blkd -p platformd --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init consoled minixfsd vfsd persistprobe virtio-blkd platformd; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_persist.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_persist.ncl" \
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
if grep -aq "PERSISTPROBE_OK" "$OUT/serial.log" && ! grep -aq "PERSISTPROBE_FAIL" "$OUT/serial.log"; then
  echo "PERSIST_SMOKE_PASS"; exit 0
fi
grep -a "\[persistprobe\]\|\[vfsd\]\|\[minixfsd\]\|\[init\]\|PERSIST" "$OUT/serial.log" | tail -20 || true
echo "PERSIST_SMOKE_FAIL"; exit 1
