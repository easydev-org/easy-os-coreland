#!/usr/bin/env bash
# session_regress.sh — per-client Session framework test. Boots sessionver as the
# root task; it spawns a session server + TWO concurrent clients that each OPEN
# their own session (handing the server a private reply-endpoint cap) and run
# inc/inc/inc/dec/get. Each client must see only ITS OWN per-session counter
# (1,2,3,2,2). Success = SESSION_OK (0x6340).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/sessreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild sessionver + its embedded srv/cli so the test uses current code.
cd "$S"
cargo build --release --offline -p sessionver --bin sessionver_srv >/dev/null 2>&1
cp -f "$TGT/sessionver_srv" sessionver/src/srv.elf
cargo build --release --offline -p sessionver --bin sessionver_cli >/dev/null 2>&1
cp -f "$TGT/sessionver_cli" sessionver/src/cli.elf
cargo build --release --offline -p sessionver --bin sessionver >/dev/null 2>&1

strip -s -o "$W/sessionver.elf" "$TGT/sessionver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 40 "rdi=25408|rdi=25423" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/sessionver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def first(t):
    xs=[v for v in vals if (v&0xffff)==t]; return xs[0] if xs else None
launch=has(0x6350); ok=has(0x6340); bad=has(0x634F)
sids=[(v>>16)&0xffff for v in vals if (v&0xffff)==0x6320]
ids=[(v>>16)&0xffff for v in vals if (v&0xffff)==0x6320]
print(f"session: launch={launch} session_ids={ids} ok={ok} bad={bad}")
good=launch and ok and not bad
print("SEQ: SESSION_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
