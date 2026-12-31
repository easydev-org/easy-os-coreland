#!/usr/bin/env bash
# unix_smoke.sh — AF_UNIX socketpair + SCM_RIGHTS capability-passing QEMU smoke
# (P2-3). Boots zoned + unixd + unixprobe (unixprobe requires IF_AF_UNIX=25).
# Checks socketpair send/recv, SCM_RIGHTS Frame cap transfer (the receiver
# gets a real Frame cap with the same physical address), close/EPIPE and the
# zoned OP_CHECK_EDGE delegation. Success: UNIXPROBE_OK.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-unix}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p platformd -p vmmd -p zoned -p unixd -p unixprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd vmmd zoned unixd unixprobe; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_unix.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_unix.ncl" \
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
if grep -aq "UNIXPROBE_OK" "$OUT/serial.log" && ! grep -aq "UNIXPROBE_FAIL" "$OUT/serial.log"; then
  echo "UNIX_SMOKE_PASS"; exit 0
fi
grep -a "\[unixprobe\]\|\[unixd\]\|\[init\]\|UNIX" "$OUT/serial.log" | tail -20 || true
echo "UNIX_SMOKE_FAIL"; exit 1
