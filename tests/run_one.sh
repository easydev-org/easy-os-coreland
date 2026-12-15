#!/usr/bin/env bash
# run_one.sh <crate> — isolated single-server smoke test (developer edit loop).
#
# Builds <crate>, boots it as the sole root task (the kernel grants it one OPEN
# endpoint), runs for a few seconds, and PASSES if the server comes up and keeps
# serving without faulting/exiting. This is the fast inner loop for writing a new
# server: no full boot image, no init/manifest — just your crate.
#
# For a crate that also ships a companion client binary (a "<crate>_mockclient"
# or an existing *_regress.sh), prefer that richer test; this covers "does it boot
# and stay alive", which catches the most common first-day mistakes (bad entry,
# missing endpoint grant, panic loop).
#
# Usage:
#   bash tests/run_one.sh my_service
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
CRATE="${1:?usage: run_one.sh <crate>}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W="/tmp/runone_$CRATE"
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"

echo "[run_one] building $CRATE ..."
( cd "$S" && cargo build --release --offline -p "$CRATE" )
BIN="$TGT/$CRATE"
[ -x "$BIN" ] || { echo "[run_one] ERROR: no binary at $BIN (is the [[bin]] name '$CRATE'?)"; exit 2; }
strip -s -o "$W/$CRATE.elf" "$BIN"

pkill -9 qemu-system 2>/dev/null || true; sleep 1
echo "[run_one] booting $CRATE as root task (6s) ..."
# Boot with the crate as the sole init. Two success signals:
#   * a user #PF / fault line, or
#   * the root task exiting (a server should stay resident), or
#   * the kernel panicking
# all indicate FAILURE. Otherwise (still serving) it is a PASS.
bash "$HERE/_qemu_run.sh" "$W/serial.log" 6 "runs=1" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/$CRATE.elf" -kernel "$K/build/kernel.elf" || true

python3 - "$W/serial.log" "$CRATE" <<'PY'
import sys
log=open(sys.argv[1],"rb").read().decode("latin1")
crate=sys.argv[2]
booted = "spawned root task" in log
fault  = ("(user) -> delegate" in log) or ("#PF" in log and "user" in log)
panic  = "panicked" in log or "KERNEL PANIC" in log.upper()
# The root task exiting on its own is normal only for a one-shot program; a server
# must stay resident, so an explicit exit from the root is a failure here.
exited = "task 1 exit" in log
ok = booted and not fault and not panic and not exited
print(f"[run_one] {crate}: booted={booted} fault={fault} panic={panic} exited={exited}")
print("SEQ: RUNONE_PASS" if ok else "SEQ: FAIL")
if not ok:
    # Echo a short tail to make the failure actionable.
    print("---- serial tail ----")
    print("\n".join(log.splitlines()[-15:]))
sys.exit(0 if ok else 1)
PY
