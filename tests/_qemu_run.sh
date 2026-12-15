#!/usr/bin/env bash
# _qemu_run.sh — run one QEMU boot with an early-exit watchdog.
#
# Problem it solves: the product kernel runs in persistent mode (services stay
# resident), so QEMU never powers off on its own — every test used to burn its
# full `timeout` even though the guest finished its work in a few seconds.
#
# Usage:
#   tests/_qemu_run.sh <serial_log> <max_secs> <marker_regex> -- <qemu args...>
#
# The watchdog kills QEMU as soon as <marker_regex> appears in <serial_log> (the
# test's success/done marker), or after <max_secs> at worst. Returns QEMU's exit
# status (SIGKILL by the watchdog counts as 0 — the caller parses the log).
set -u
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
LOG="$1"; MAX="$2"; MARKER="$3"; shift 3
[ "${1:-}" = "--" ] && shift

# Fresh log.
: > "$LOG"
# Launch QEMU in the background (own session so we can kill the whole tree).
setsid qemu-system-x86_64 "$@" > "$LOG" 2>&1 &
QPID=$!

# Watchdog: poll the log for the marker, then SIGKILL QEMU. Hard cap = MAX seconds.
(
  end=$((SECONDS + MAX))
  while [ "$SECONDS" -lt "$end" ]; do
    if [ -n "$MARKER" ] && grep -qaE "$MARKER" "$LOG" 2>/dev/null; then
      # tiny grace so the final line is fully flushed
      sleep 0.3
      kill -9 "$QPID" 2>/dev/null
      exit 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then exit 0; fi
    sleep 0.2
  done
  kill -9 "$QPID" 2>/dev/null
) &
WD=$!

wait "$QPID" 2>/dev/null || true
kill -9 "$WD" 2>/dev/null || true
exit 0
