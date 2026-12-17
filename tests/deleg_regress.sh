#!/usr/bin/env bash
# deleg_regress.sh — issue #4/#5/#6 regression: Unix-syscall delegation to a
# supervisor + task-control ownership gates.
#
# Boots delegver as the root task. It spawns deleg_guest (a raw `int 0x80`
# guest, no easyrt syscalls), marks it as a delegated Unix guest, and services
# 3 back-to-back delegated calls + a final report call by reading the parked
# register frame (sup_getregs) and writing return values (sup_set_ret). This
# checks issue #4 (syscall delegation), issue #6 (%rax delivery + PC advance
# across successive calls) and that the guest saw 0x1000/0x2000/0x3000.
# It then spawns deleg_bad (non-delegated) with the parent's tid in its STARTUP
# page and verifies the child's cross-task kill/getregs/set_unix_sup/set_ret
# attacks are all denied (issue #5 ownership gates).
# Success = DELEG_ALL_OK (0x64E0).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/delegreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild delegver + embedded guest/child so the test never runs stale ELFs.
( cd "$S" \
  && cargo build --release --offline -p delegver --bin deleg_guest >/dev/null 2>&1 && cp -f "$TGT/deleg_guest" delegver/src/deleg_guest.elf \
  && cargo build --release --offline -p delegver --bin deleg_bad >/dev/null 2>&1 && cp -f "$TGT/deleg_bad" delegver/src/deleg_bad.elf \
  && cargo build --release --offline -p delegver --bin delegver >/dev/null 2>&1 && cp -f "$TGT/delegver" "$U/delegver.elf" )
strip -s -o "$W/delegver.elf" "$TGT/delegver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 25 "rdi=25824|rdi=25823" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/delegver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def hi(t):
    for v in vals:
        if (v&0xffff)==t: return (v>>16)&0xffff
    return None
up=has(0x64A0); calls=hi(0x64B0); obs=hi(0x64B1); issue5=hi(0x64B2)
denied=has(0x64D0); ok=has(0x64E0); bad=has(0x64EF)
print(f"deleg: up={up} calls={calls} first_ret={obs} bad_exit={issue5} denied={denied} ok={ok} bad={bad}")
good=up and calls==3 and obs==0x1000 and issue5==0 and denied and ok and not bad
print("SEQ: DELEG_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
