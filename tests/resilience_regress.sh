#!/usr/bin/env bash
# resilience_regress.sh — fault-supervision (auto-restart) test. Boots resolverver
# (root task) which supervises a crashy service exactly like init:
#   srv1 binds a caller then crashes -> client gets CALL_PEER_DIED
#   -> supervisor sees ST_FAULTED, kills + respawns srv2 (healthy)
#   -> client retries, gets 0x600D.
# Success = RESTART_OK (0x7190). Proves a crashed service is AUTOMATICALLY RESTARTED
# (the self-healing property), not just observed as dead.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/resolvereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild resolverver + embedded srv1/srv2/cli so the test never runs stale ELFs.
( cd "$S" \
  && cargo build --release --offline -p resolverver --bin resolverver_srv1 >/dev/null 2>&1 && cp -f "$TGT/resolverver_srv1" resolverver/src/srv1.elf \
  && cargo build --release --offline -p resolverver --bin resolverver_srv2 >/dev/null 2>&1 && cp -f "$TGT/resolverver_srv2" resolverver/src/srv2.elf \
  && cargo build --release --offline -p resolverver --bin resolverver_cli >/dev/null 2>&1 && cp -f "$TGT/resolverver_cli" resolverver/src/cli.elf \
  && cargo build --release --offline -p resolverver --bin resolverver >/dev/null 2>&1 && cp -f "$TGT/resolverver" "$U/resolverver.elf" )
strip -s -o "$W/resolverver.elf" "$TGT/resolverver"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 30 "rdi=29072|rdi=29087" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/resolverver.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
launch=has(0x71C0); srv1=has(0x71D0); crashing=has(0x71D2)
peer=has(0x71E4); restarting=has(0x71C6); srv2=has(0x71F0); served=has(0x71D4)
ok=has(0x7190); bad=has(0x719F)
print(f"resilience: launch={launch} srv1={srv1} crashing={crashing} peer_died={peer} "
      f"restarting={restarting} srv2={srv2} served={served} ok={ok} bad={bad}")
good=launch and crashing and peer and restarting and srv2 and ok and not bad
print("SEQ: RESILIENCE_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
