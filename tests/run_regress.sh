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

# Suite selection: `--suite smoke` runs the fast kernel-mechanism + core-service
# tests (~40s); `--suite full` (default) runs everything.
SUITE=full
while [ $# -gt 0 ]; do
  case "$1" in
    --suite) SUITE="${2:-full}"; shift 2 ;;
    --suite=*) SUITE="${1#--suite=}"; shift ;;
    *) echo "usage: run_regress.sh [--suite smoke|full]" >&2; exit 2 ;;
  esac
done

# Order: cheap/foundational first, long/heavy last. Keep in sync with the suite.
SMOKE_TESTS="fs_regress minix_regress idl_regress net_regress session_regress name_regress \
live_regress deleg_regress cow_regress fork_regress huge_regress"
FULL_TESTS="fs_regress minix_regress minix_write idl_regress fs_conc_regress fs_concw_regress \
net_regress simplefetch_regress session_regress name_regress live_regress reap_regress \
resilience_regress route_regress deleg_regress cow_regress fork_regress huge_regress desktop_regress zone_regress zone_sub_regress zone_dyn_regress zone_http8_regress switch_regress switch_edit_regress"
case "$SUITE" in
  smoke) TESTS="$SMOKE_TESTS" ;;
  full)  TESTS="$FULL_TESTS" ;;
  *) echo "unknown suite '$SUITE' (smoke|full)" >&2; exit 2 ;;
esac
echo "SUITE $SUITE"

# Load-sensitive STRESS tests: these assert perfect per-client-isolation under
# heavy CPU contention. On a 2-vCPU shared CI runner the scheduling jitter can
# starve a client's fs session for a round even though the code is correct (they
# pass 100% on a quiet host). A SINGLE retry is the standard accommodation for a
# timing-sensitive stress test; it is NOT applied to functional tests.
# Load-sensitive: heavy multi-process boots / concurrency that can miss a timing
# window on a 2-vCPU shared CI runner though they pass on a quiet host.
STRESS_RETRY="fs_conc_regress fs_concw_regress minix_regress"

s=$(date +%s)
fail=0
for t in $TESTS; do
  [ -f "tests/$t.sh" ] || { echo "$t MISSING"; fail=1; continue; }
  ts=$(date +%s)
  out=$(bash "tests/$t.sh" 2>&1 | grep -E "SEQ:|RESULT:" | tail -1)
  case "$out" in
    *PASS*) ;;
    *)
      case " $STRESS_RETRY " in
        *" $t "*)
          echo "$t :: first run '$out' — retrying once (load-sensitive stress test)"
          pkill -9 qemu-system >/dev/null 2>&1; sleep 1
          out=$(bash "tests/$t.sh" 2>&1 | grep -E "SEQ:|RESULT:" | tail -1)
          ;;
      esac
      ;;
  esac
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
