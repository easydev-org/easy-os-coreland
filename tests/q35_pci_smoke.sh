#!/usr/bin/env bash
# q35_pci_smoke.sh — P3-4 PCI driver coverage smoke.
#
# Boots the full coreland system on QEMU q35 with PCI virtio devices:
#   * virtio-net-pci  (PCI network driver: virtio-netd + netd)
#   * virtio-blk-pci  (PCI storage driver: stored / rootfs store)
#   * virtio-gpu-pci  (PCI display driver: virtio-gpud + displayd)
#   * intel-iommu     (VT-d DMA-domain broker: platformd)
# and asserts the serial log shows the PCI ECAM enumeration, the GPU scanout,
# netd/netstack policy, the store generation checks and all probes passing
# (Q35_PCI_PASS).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-q35-pci}"
Q35=1 QEMU_TIMEOUT="${Q35_TIMEOUT:-120}" CORE_QEMU_OUT="$OUT" timeout 900 bash "$ROOT/tests/run_qemu.sh" > "$OUT.log" 2>&1 || true
SER="$OUT/serial.log"
fail=0
check() {
  if tr -d '\r' < "$SER" 2>/dev/null | grep -aqF "$1"; then
    echo "[q35] ok: $1"
  else
    echo "[q35] MISSING: $1"; fail=1
  fi
}
if grep -aqF "QEMU_Q35_PASS" "$OUT.log" 2>/dev/null; then echo "[q35] ok: QEMU_Q35_PASS"; else echo "[q35] MISSING: QEMU_Q35_PASS"; fail=1; fi
check "[virtio-gpud] scanout 1024x768"
check "[dynprobe] platform pci ecam ok"
check "[dynprobe] platform irq issue ok"
check "[dynprobe] net protocol breadth ok"
check "[capcheck] store generation A/B ok"
check "CAPCHECK_OK"
check "VFSPROBE_OK"
check "DYNPROBE_OK"
check "VMMPROBE_OK"
if [ "$fail" = "0" ]; then echo "Q35_PCI_PASS"; else echo "Q35_PCI_FAIL"; exit 1; fi
