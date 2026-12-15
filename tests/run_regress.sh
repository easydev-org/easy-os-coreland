#!/usr/bin/env bash
# run_regress.sh — canonical full regression runner (local + CI).
#
# Requires EASY_KERNEL and EASY_USERLAND (no default fallback — every test enforces
# this too). Runs each test, printing "<name> <secs>s :: <SEQ/RESULT>" and a TOTAL.
# Between tests it kills QEMU and waits for it to actually exit, so tests never
# race on a leftover VM.
set -u
: "${EASY_KERNEL:?EASY_KERNEL must be set (dir containing build/kernel.elf and testprog/mkmanifest.py)}"
: "${EASY_USERLAND:?EASY_USERLAND must be set (dir containing build/, tools/mkcpio.py)}"

HERE="$(cd "$(dirname "$0")" && pwd)"
cd "$HERE/.."

# Order: cheap/foundational first, long/heavy last. Keep in sync with the suite.
TESTS="fs_regress minix_regress minix_write idl_regress fs_conc_regress fs_concw_regress \
net_regress simplefetch_regress session_regress name_regress live_regress reap_regress \
resilience_regress route_regress desktop_regress"

s=$(date +%s)
fail=0
for t in $TESTS; do
  [ -f "tests/$t.sh" ] || { echo "$t MISSING"; fail=1; continue; }
  ts=$(date +%s)
  out=$(bash "tests/$t.sh" 2>&1 | grep -E "SEQ:|RESULT:" | tail -1)
  te=$(date +%s)
  echo "$t $((te-ts))s :: ${out:-<no marker>}"
  case "$out" in
    *PASS*) ;;
    *)
      fail=1
      # Surface WHY: dump the tail of whatever serial/log files this test wrote.
      # Dump only the SINGLE most-recently-modified log (this test's serial), so the
      # tail is not polluted by other tests' logs.
      L=$(ls -t /tmp/*.log /tmp/*/serial.log 2>/dev/null | head -1)
      if [ -n "$L" ] && [ -f "$L" ]; then
        echo "----- tail $L -----"; tail -n 20 "$L" || true
      fi
      ;;
  esac
  pkill -9 qemu-system >/dev/null 2>&1
  pkill -f host.py >/dev/null 2>&1
  for _ in $(seq 1 50); do pgrep -x qemu-system >/dev/null 2>&1 || break; sleep 0.1; done
done
echo "TOTAL $(( $(date +%s)-s ))s"
[ "$fail" -eq 0 ] && echo "REGRESS_ALL_PASS" || { echo "REGRESS_FAIL"; exit 1; }
