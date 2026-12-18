#!/usr/bin/env bash
# huge_regress.sh — seL4-sized Frame objects (2 MiB large page): retype a 2 MiB
# Frame from a 2 MiB-aligned untyped, map it at a 2 MiB-aligned VA as one huge
# leaf, run a delegated task that accesses it, VSPACE_PROTECT the huge leaf RO
# (whole 2 MiB in one call), verify a write faults, restore RW, verify the
# retried store, and verify an overlapping 4K map is refused.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/hugereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
( cd "$S" \
  && cargo build --release --offline -p hugever --bin huge_guest >/dev/null 2>&1 && cp -f "$TGT/huge_guest" hugever/src/huge_guest.elf \
  && cargo build --release --offline -p hugever --bin hugever >/dev/null 2>&1 && cp -f "$TGT/hugever" "$U/hugever.elf" )
strip -s -o "$W/hugever.elf" "$TGT/hugever"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 25 "rdi=29169|rdi=29170|rdi=29171|rdi=29172|rdi=29173|rdi=29174|rdi=29175|rdi=29176|rdi=29168" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/hugever.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<"PY"
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
ok = any((v&0xffff)==0x71f1 and ((v>>16)&1)==1 for v in vals)
print("huge:", [hex(v>>16) for v in vals if (v&0xffff)==0x71f1][:1])
print("SEQ: HUGE_ALL_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
