#!/usr/bin/env bash
# idl_regress.sh — IDL transport regression. Boots idlver as the root task (a raw
# ELF initrd, no fs/blk needed). idlver spawns the calc server + client and grants
# them two Endpoint OBJECTS by capability order (no numeric ids); the client
# exercises every generated method, including `count_bytes(buffer)` which now
# travels over a SHARED DATASPACE (zero-copy, 300 bytes) instead of inline words.
# Success = idlver logs CALC_IDL_OK (0x6340); client exit code 0.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
W=/tmp/idlreg
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
TGT="$S/target/x86_64-unknown-none/release"

# Rebuild idlver's embedded server/client so the test always uses the current IDL.
cd "$S"
cargo build --release -p calcserver_rs -p calcclient_rs >/dev/null 2>&1
cp -f "$TGT/calcserver_rs" idlver/src/calcserver.elf
cp -f "$TGT/calcclient_rs" idlver/src/calcclient.elf
cargo build --release -p idlver >/dev/null 2>&1

strip -s -o "$W/idlver.elf" "$TGT/idlver"
# Boot a raw ELF initrd (the kernel treats a non-cpio module as the root task ELF).
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 40 "rdi=25408" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/idlver.elf" -kernel "$K/build/kernel.elf"

python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(tag): return any((v & 0xffff)==tag for v in vals)
up   = has(0x6301)
ok   = has(0x6340)
bad  = has(0x63B0)
sbad = has(0x63BA)  # client-internal assertion failure
print(f"IDL: idlver_up={up} calc_ok={ok} calc_bad={bad or sbad}")
good = up and ok and not bad and not sbad
print("SEQ: IDL_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
