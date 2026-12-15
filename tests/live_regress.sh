#!/usr/bin/env bash
# live_regress.sh — liveness / crash-resilience test. Boots livever (root task):
#   A) a client Calls a server that the launcher KILLS mid-call -> the Call must
#      return CALL_PEER_DIED (0x6391), not hang;
#   B) a client Calls an endpoint nobody serves with a deadline -> CALL_TIMEOUT
#      (0x6392), not hang.
# Success = LIVE_OK (0x6390). Proves a crashed/hung service is a recoverable
# error, not a permanent deadlock (the property downstream server devs rely on).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/livereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild livever + embedded srv/clia/clib so the test never runs stale ELFs.
( cd "$S" \
  && cargo build --release --offline -p livever --bin livever_srv >/dev/null 2>&1 && cp -f "$TGT/livever_srv" livever/src/srv.elf \
  && cargo build --release --offline -p livever --bin livever_clia >/dev/null 2>&1 && cp -f "$TGT/livever_clia" livever/src/clia.elf \
  && cargo build --release --offline -p livever --bin livever_clib >/dev/null 2>&1 && cp -f "$TGT/livever_clib" livever/src/clib.elf \
  && cargo build --release --offline -p livever --bin livever >/dev/null 2>&1 && cp -f "$TGT/livever" "$U/livever.elf" )
strip -s -o "$W/livever.elf" "$TGT/livever"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
# Watchdog stops early on LIVE_OK (0x6390=25488) or LIVE_FAIL (0x639F=25503).
bash "$HERE/_qemu_run.sh" "$W/serial.log" 20 "rdi=25488|rdi=25503" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/livever.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
launch=has(0x6394); ok=has(0x6390); bad=has(0x639F)
srv_recv=has(0x6395); calling=has(0x6396)
peer=has(0x6391); tmout=has(0x6392)
print(f"live: launch={launch} srv_recv={srv_recv} calling={calling} peer_died={peer} timeout={tmout} ok={ok} bad={bad}")
good=launch and calling and peer and tmout and ok and not bad
print("SEQ: LIVE_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
