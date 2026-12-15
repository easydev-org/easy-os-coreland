#!/usr/bin/env bash
# reap_regress.sh — crashed-client session reaping test. Client A opens a session
# then dies WITHOUT sending CLOSE; the server must reap A's dead slot (otherwise
# MAX_SESSIONS would leak and eventually refuse new clients). Client B, opened
# AFTER A died, must still be served. Success = REAP_PASS (0x71A9).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/reapreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
( cd "$S" \
  && cargo build --release --offline -p reapver --bin reapver_srv >/dev/null 2>&1 && cp -f "$TGT/reapver_srv" reapver/src/srv.elf \
  && cargo build --release --offline -p reapver --bin reapver_cli >/dev/null 2>&1 && cp -f "$TGT/reapver_cli" reapver/src/cli.elf \
  && cargo build --release --offline -p reapver --bin reapver >/dev/null 2>&1 && cp -f "$TGT/reapver" "$U/reapver.elf" )
strip -s -o "$W/reapver.elf" "$TGT/reapver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
# Watchdog early-exit on REAP_PASS (0x71A9=29105) or REAP_FAIL (0x71AF=29119).
bash "$HERE/_qemu_run.sh" "$W/serial.log" 60 "rdi=29105|rdi=29119" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/reapver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
launch=has(0x71C0); reaped=has(0x71A0); ok=has(0x71A9); bad=has(0x71AF)
print(f"reap: launch={launch} reaped={reaped} ok={ok} bad={bad}")
good=launch and reaped and ok and not bad
print("SEQ: REAP_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
