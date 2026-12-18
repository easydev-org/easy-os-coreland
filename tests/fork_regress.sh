#!/usr/bin/env bash
# fork_regress.sh — issue #18: two delegated tasks in two VSpaces sharing a COW
# data Frame with independent trap-frame pages must not corrupt each other.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/forkreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
( cd "$S" \
  && cargo build --release --offline -p forkver --bin fork_guest >/dev/null 2>&1 && cp -f "$TGT/fork_guest" forkver/src/fork_guest.elf \
  && cargo build --release --offline -p forkver --bin forkver >/dev/null 2>&1 && cp -f "$TGT/forkver" "$U/forkver.elf" )
strip -s -o "$W/forkver.elf" "$TGT/forkver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 25 "rdi=29160|rdi=29152" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/forkver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<"PY"
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
ok = any((v&0xffff)==0x71E0 and ((v>>16)&1)==1 for v in vals)
print("fork:", [hex(v>>16) for v in vals if (v&0xffff)==0x71E0][:1])
print("SEQ: FORK_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
