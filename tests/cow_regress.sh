#!/usr/bin/env bash
# cow_regress.sh — issue #16 regression: VSPACE_PROTECT on a parked task leaves no
# stale writable TLB entry, so user-space COW (protect RO -> write faults ->
# server restores RW -> retry) works.
# Also checks #17 surface: TCB_RESUME_WAIT (resume_and_wait) and the clock page
# high-resolution ns/counter fields. Success = 0x64F0 bit0 = 1 (COW_ALL_OK).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/cowreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
( cd "$S" \
  && cargo build --release --offline -p cowver --bin cow_guest >/dev/null 2>&1 && cp -f "$TGT/cow_guest" cowver/src/cow_guest.elf \
  && cargo build --release --offline -p cowver --bin cowver >/dev/null 2>&1 && cp -f "$TGT/cowver" "$U/cowver.elf" )
strip -s -o "$W/cowver.elf" "$TGT/cowver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 25 "rdi=25839|rdi=25840|rdi=25808|rdi=25809|rdi=25810|rdi=25811|rdi=25812|rdi=25813|rdi=25814|rdi=25815|rdi=25816" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/cowver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<"PY"
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def g(t): return [(v>>16) for v in vals if (v&0xffff)==t]
ok = any((v & 0xffff)==0x64f0 and ((v>>16)&1)==1 for v in vals)
print("cow:", g(0x64f0)[:3])
print("SEQ: COW_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
