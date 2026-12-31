#!/usr/bin/env bash
# vmm_a64_smoke.sh — aarch64 EL2 vmmd VCPU smoke (P2.2).
# Boots consoled + timerd + vmmd + vmmprobe under qemu-system-aarch64 with
# -machine virt,virtualization=on -cpu max (EL2/VHE). vmmd runs a `hvc #0`
# guest and prints EASYOS_VMM_OK; vmmprobe exercises the IF_VMM protocol.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=aarch64-unknown-none
OUT="${CORE_QEMU_OUT:-/tmp/coreland-vmm-a64}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash scripts/build-full-arch.sh aarch64 >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p consoled -p timerd -p vmmd -p vmmprobe --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init consoled timerd vmmd vmmprobe; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_vmm_a64.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/manifest.bin" --nickel "$HERE/qemu_vmm_a64.ncl" \
  --disk "$OUT/disk.img" --disk-blocks 16384 --rootfs-service imagefsd "$OUT/elfs" >/dev/null 2>&1
cp "$K/build/kernel-aarch64.elf" "$OUT/kernel.elf"
SZ=$(stat -c%s "$OUT/elfs/init")
INITRD=0x44000000; DTB_ADDR=0x48000000
qemu-system-aarch64 -machine virt,virtualization=on,dumpdtb="$OUT/base.dtb" -cpu max -smp 2 -m 256M -nographic >/dev/null 2>&1 || true
dtc -I dtb -O dts "$OUT/base.dtb" -o "$OUT/base.dts" 2>/dev/null
sed "s|chosen {|chosen { linux,initrd-start = <0x$(printf %x $INITRD)>; linux,initrd-end = <0x$(printf %x $((INITRD + SZ)))>;|" \
  "$OUT/base.dts" > "$OUT/t.dts"
dtc -I dts -O dtb "$OUT/t.dts" -o "$OUT/t.dtb" 2>/dev/null
cat > "$OUT/run.sh" <<RUN
#!/usr/bin/env bash
cd \$(dirname \$0)
rm -f serial.log
timeout 60 qemu-system-aarch64 -machine virt,virtualization=on -cpu max -smp 1 -m 256M -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file=disk.img,readonly=on,if=none,format=raw \
  -device virtio-blk-device,drive=hd0 \
  -device loader,file=t.dtb,addr=$DTB_ADDR,force-raw=on \
  -device loader,file=elfs/init,addr=$INITRD,force-raw=on \
  -kernel kernel.elf > serial.log 2>&1
RUN
chmod +x "$OUT/run.sh"
bash "$OUT/run.sh" || true
# The vmmd protocol probe (vmmprobe) exercises the x86 exit-reason protocol
# (CPUID 10 / HLT 12); the aarch64 smoke asserts the EL2 VCPU path itself
# (stage-2 + VCPU + `hvc #0` -> VCPUFault label 8 / EC 0x16).
if grep -aq "EASYOS_VMM_OK" "$OUT/serial.log" && grep -aq "aarch64 guest hvc -> VCPUFault" "$OUT/serial.log" \
  ; then
  echo "VMM_A64_SMOKE_PASS"; exit 0
fi
grep -a "\[vmmd\]\|\[vmmprobe\]\|\[init\]\|VMM" "$OUT/serial.log" | tail -25 || true
echo "VMM_A64_SMOKE_FAIL"; exit 1
