#!/usr/bin/env bash
# issue29_30_smoke.sh — regressions for coreland issues #29 and #30.
#
# Run A (issue #29): boot WITHOUT a rootfs blob so imagefsd has no CUBEIMG1
#   image. Previously it called e::exit(1) -> kernel DebugHalt froze the whole
#   VM. Expected: imagefsd stays alive serving ENOENT, and a client that fails
#   (vfsprobe) and calls e::exit(1) is turned into a supervised fault
#   (`[mk] DebugHalt tid=N (task stopped, supervised)`, init restarts it).
# Run B (issue #30): manifest uses memd with its DEFAULT pool_bits (now 27 =
#   128 MiB) and safecheck reserves a 20 MiB Vec through easy-alloc; the old
#   16 MiB default could not satisfy a 16 MiB growth chunk. Expected:
#   `[memd] pool_bits=27`, `[safecheck] SAFECHECK_OK`.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
TGT=x86_64-unknown-none
OUT="${CORE_QEMU_OUT:-$HOME/tmp/coreland-issue29-30}"
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
( cd "$K" && bash build.sh >/dev/null )
( cd "$ROOT" && cargo build --release -p init -p platformd -p stored -p consoled -p timerd -p imagefsd -p vfsprobe -p memd -p safecheck --target "$TGT" >/dev/null )
cargo build --manifest-path "$ROOT/easy-manifests/Cargo.toml" --target x86_64-unknown-linux-gnu >/dev/null
for b in init platformd stored consoled timerd imagefsd vfsprobe memd safecheck; do cp "$ROOT/target/$TGT/release/$b" "$OUT/elfs/$b"; done
EM="$ROOT/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
cat > "$OUT/a.ncl" <<NCL
let platformd = import "$ROOT/platformd/service.ncl" in
let stored = import "$ROOT/stored/service.ncl" in
let consoled = import "$ROOT/consoled/service.ncl" in
let timerd = import "$ROOT/timerd/service.ncl" in
let imagefsd = import "$ROOT/imagefsd/service.ncl" in
let vfsprobe = import "$ROOT/tests/vfsprobe/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    imagefsd.apply { deps = ["stored"] },
    vfsprobe.apply { deps = ["imagefsd"] },
  ],
}
NCL
cat > "$OUT/b.ncl" <<NCL
let platformd = import "$ROOT/platformd/service.ncl" in
let stored = import "$ROOT/stored/service.ncl" in
let consoled = import "$ROOT/consoled/service.ncl" in
let timerd = import "$ROOT/timerd/service.ncl" in
let memd = import "$ROOT/memd/service.ncl" in
let safecheck = import "$ROOT/tests/safecheck/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    memd.apply {},
    safecheck.apply { deps = ["memd", "timerd"] },
  ],
}
NCL
# Pad init ELF to a 4 KiB multiple (QEMU PVH -initrd placement would otherwise
# overlap the ACPI table page at 0x3ffff000, see run_qemu.sh).
python3 - "$OUT/elfs/init" <<'PYPAD'
import sys
p = sys.argv[1]
d = open(p, "rb").read()
pad = (-len(d)) % 4096
if pad: open(p, "wb").write(d + b"\0" * pad)
PYPAD
"$EM" "$OUT/a_bin" --nickel "$OUT/a.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/a_bin" --nickel "$OUT/a.ncl" --disk "$OUT/a.img" --disk-blocks 16384 "$OUT/elfs" >/dev/null 2>&1
"$EM" "$OUT/b_bin" --nickel "$OUT/b.ncl" --check "$OUT/elfs" >/dev/null
"$EM" "$OUT/b_bin" --nickel "$OUT/b.ncl" --disk "$OUT/b.img" --disk-blocks 16384 "$OUT/elfs" >/dev/null 2>&1
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
run_qemu() {
  local img="$1" log="$2"
  ( cd "$OUT" && timeout 40 qemu-system-x86_64 \
    -machine microvm,pcie=on,accel=kvm -cpu host -smp 2 -m 1G -nographic -no-reboot \
    -global virtio-mmio.force-legacy=false \
    -drive id=hd0,file="$img",if=none,format=raw -device virtio-blk-device,drive=hd0 \
    -initrd elfs/init -kernel kernel.elf > "$log" 2>&1 || true )
}
run_qemu a.img a.log
run_qemu b.img b.log
ok=1
if ! grep -aq "no rootfs: serving ENOENT" "$OUT/a.log"; then echo "A: imagefsd did not stay alive (BadFs)"; ok=0; fi
if ! grep -aq "\[mk\] DebugHalt tid=" "$OUT/a.log"; then echo "A: e::exit was not converted to a supervised task stop"; ok=0; fi
if grep -aq "^\[mk\] DebugHalt$" "$OUT/a.log"; then echo "A: whole-machine DebugHalt happened"; ok=0; fi
if ! grep -aq "\[init\] restarting vfsprobe" "$OUT/a.log"; then echo "A: init did not restart the exited service"; ok=0; fi
if ! grep -aq "\[memd\] pool_bits=27" "$OUT/b.log"; then echo "B: memd default pool_bits is not 27"; ok=0; fi
if ! grep -aq "SAFECHECK_OK" "$OUT/b.log"; then echo "B: safecheck failed with the default memd pool"; ok=0; fi
if [ "$ok" = "1" ]; then echo "ISSUE29_30_SMOKE_PASS"; exit 0; fi
echo "--- run A ---"; tr -d '\r' < "$OUT/a.log" | grep -a -E "imagefsd|vfsprobe|DebugHalt|init\] (fault|restarting|restarted)" | tail -12 || true
echo "--- run B ---"; tr -d '\r' < "$OUT/b.log" | grep -a -E "memd|safecheck|init\] " | tail -12 || true
echo "ISSUE29_30_SMOKE_FAIL"; exit 1
