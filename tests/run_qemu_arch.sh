#!/usr/bin/env bash
# run_qemu_arch.sh <aarch64|riscv64> — coreland QEMU TCG regression for
# aarch64/riscv64 (issue #20).
#
# Boots the real full microkernel + init + platformd + consoled + timerd +
# archprobe from a disk manifest (virtio-blkd) under qemu-system-aarch64 /
# qemu-system-riscv64 and asserts ARCHPROBE_OK:
#   * platformd inventory over IF_PLATFORM (OP_INFO/OP_DEVICE_COUNT/OP_LIST);
#   * OP_DEVICE_BY_ID returns a real MMIO Frame cap whose virtio-mmio magic,
#     version and DeviceID read back through the mapping;
#   * OP_IRQ_ISSUE returns a usable seL4 IRQHandler (bind Notification,
#     AckIRQ, ClearIRQHandler, notification signal).
#
# Env: EASY_KERNEL (kernel repo), QEMU_TIMEOUT (default 90).
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
ARCH="${1:?usage: run_qemu_arch.sh aarch64|riscv64}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
case "$ARCH" in
  aarch64) TGT=aarch64-unknown-none; KELF=build/kernel-aarch64.elf; QEMU=qemu-system-aarch64;;
  riscv64) TGT=riscv64gc-unknown-none-elf; KELF=build/kernel-riscv64.elf; QEMU=qemu-system-riscv64;;
  *) echo "unknown arch $ARCH" >&2; exit 2;;
esac
OUT="${CORE_QEMU_OUT:-/tmp/coreland-qemu-$ARCH}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
echo "[qemu-$ARCH] building kernel ($K)"
( cd "$K" && bash scripts/build-full-arch.sh "$ARCH" >/dev/null )
echo "[qemu-$ARCH] building coreland services"
( cd "$ROOT" && cargo build --release -p init -p platformd -p consoled -p timerd -p archprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd consoled timerd archprobe; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system_arch.ncl" --check "$OUT/elfs" 2>&1 | sed "s/^/[qemu-$ARCH] /"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_system_arch.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 --rootfs-service imagefsd "$OUT/elfs" 2>&1 | sed "s/^/[qemu-$ARCH] /"
cp "$K/$KELF" "$OUT/kernel.elf"
SZ=$(stat -c%s "$OUT/elfs/init")
if [ "$ARCH" = aarch64 ]; then
  DTB_ADDR=0x48000000; INITRD=0x44000000
  "$QEMU" -machine virt,secure=on,dumpdtb="$OUT/base.dtb" -cpu cortex-a57 -smp 2 -m 256M -nographic >/dev/null 2>&1 || true
else
  DTB_ADDR=0x87000000; INITRD=0x84000000
  "$QEMU" -machine virt,dumpdtb="$OUT/base.dtb" -bios none -smp 2 -m 512M >/dev/null 2>&1 || true
fi
dtc -I dtb -O dts "$OUT/base.dtb" -o "$OUT/base.dts" 2>/dev/null
sed "s|chosen {|chosen { linux,initrd-start = <0x$(printf %x $INITRD)>; linux,initrd-end = <0x$(printf %x $((INITRD + SZ)))>;|" \
  "$OUT/base.dts" > "$OUT/t.dts"
dtc -I dts -O dtb "$OUT/t.dts" -o "$OUT/t.dtb" 2>/dev/null
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f serial.log
if [ "$ARCH" = aarch64 ]; then
  $QEMU -machine virt,secure=on -cpu cortex-a57 -smp 2 -m 256M -nographic -no-reboot \
    -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file=disk.img,readonly=on,if=none,format=raw \
    -device virtio-blk-device,drive=hd0 \
    -device virtio-rng-device \
    -device loader,file=t.dtb,addr=$DTB_ADDR,force-raw=on \
    -device loader,file=elfs/init,addr=$INITRD,force-raw=on \
    -kernel kernel.elf > serial.log 2>&1 &
else
  $QEMU -machine virt -bios none -smp 2 -m 512M -nographic -no-reboot \
    -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file=disk.img,readonly=on,if=none,format=raw \
    -device virtio-blk-device,drive=hd0 \
    -device virtio-rng-device \
    -device loader,file=t.dtb,addr=$DTB_ADDR,force-raw=on \
    -device loader,file=elfs/init,addr=$INITRD,force-raw=on \
    -kernel kernel.elf > serial.log 2>&1 &
fi
QPID=\$!
DEADLINE=\$(($(date +%s) + ${QEMU_TIMEOUT:-90}))
while kill -0 \$QPID 2>/dev/null; do
  if grep -aq "ARCHPROBE_OK" serial.log 2>/dev/null || grep -aq "ARCHPROBE_FAIL" serial.log 2>/dev/null; then
    sleep 0.5; break
  fi
  if [ \$(date +%s) -ge \$DEADLINE ]; then break; fi
  sleep 0.2
done
kill \$QPID 2>/dev/null || true
wait \$QPID 2>/dev/null || true
RUN
chmod +x "$OUT/run.sh"
echo "[qemu-$ARCH] booting (timeout ${QEMU_TIMEOUT:-90}s)"
bash "$OUT/run.sh"
if grep -aq "ARCHPROBE_OK" "$OUT/serial.log"; then
  grep -a "archprobe\|PlatformClient\|platformd irq" "$OUT/serial.log" | tail -6
  echo "QEMU_ARCH_PASS $ARCH"
  exit 0
fi
echo "--- serial tail ---"
tail -40 "$OUT/serial.log" || true
echo "QEMU_ARCH_FAIL $ARCH"
exit 1
