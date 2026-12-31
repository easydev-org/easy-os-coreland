#!/usr/bin/env bash
# minix_smoke.sh — minixfsd writable filesystem + OP_CHMOD QEMU smoke
# (P3.11/P3.13). Boots only minixfsd + minixprobe (minixfsd is the single
# IF_FS_OPEN provider); minixprobe writes /persist.txt, re-opens a session,
# reads it back, chmods it, mkdir/stat/unlink. Success: MINIXPROBE_OK.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-/tmp/coreland-minix}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p consoled -p minixfsd -p minixprobe -p virtio-blkd -p platformd --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init consoled minixfsd minixprobe virtio-blkd platformd; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_minix.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_minix.ncl" \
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
if ! (grep -aq "MINIXPROBE_OK" "$OUT/serial.log" && ! grep -aq "MINIXPROBE_FAIL" "$OUT/serial.log"); then
  grep -a "\[minixprobe\]\|\[minixfsd\]\|\[init\]\|chmod err\|MINIX" "$OUT/serial.log" | tail -20 || true
  echo "MINIX_SMOKE_FAIL"; exit 1
fi
cp "$OUT/serial.log" "$OUT/serial-boot1.log"
# P1-4 reboot persistence: boot a second time with the SAME disk.img and the
# SAME manifest (the manifest lives in the disk boot region); minixfsd mounts
# the Minix filesystem from the virtio-blk disk and /keep.txt is still there.
bash "$OUT/run.sh" || true
if grep -aq "MINIXPROBE_REBOOT_OK" "$OUT/serial.log" && grep -aq "MINIXPROBE_OK" "$OUT/serial.log" \
   && ! grep -aq "MINIXPROBE_FAIL" "$OUT/serial.log"; then
  echo "MINIX_REBOOT_PASS"
  echo "MINIX_SMOKE_PASS"; exit 0
fi
grep -a "\[minixprobe\]\|\[minixfsd\]\|\[init\]\|MINIX" "$OUT/serial.log" | tail -20 || true
echo "MINIX_REBOOT_FAIL"; exit 1
