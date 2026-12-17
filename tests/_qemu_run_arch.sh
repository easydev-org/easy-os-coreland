#!/usr/bin/env bash
# _qemu_run_arch.sh — run one QEMU boot (aarch64/riscv) with an early-exit
# watchdog, the arch-neutral analogue of _qemu_run.sh.
#
# The easyos kernel runs in persistent mode (services stay resident), so QEMU
# never powers off on its own; every test used to burn its full `timeout` even
# when the guest finished in seconds. Kill QEMU as soon as the success marker
# appears in the serial log, or after <max_secs> at worst.
#
# Usage:
#   tests/_qemu_run_arch.sh <qemu_bin> <serial_log> <max_secs> <marker_regex> -- <qemu args...>
# Returns 0 always (callers parse the log). An empty marker disables early exit.
set -u
QEMU="$1"; LOG="$2"; MAX="$3"; MARKER="$4"; shift 4
[ "${1:-}" = "--" ] && shift

: > "$LOG"
setsid "$QEMU" "$@" > "$LOG" 2>&1 &
QPID=$!

(
  end=$((SECONDS + MAX))
  while [ "$SECONDS" -lt "$end" ]; do
    if [ -n "$MARKER" ] && grep -qaE "$MARKER" "$LOG" 2>/dev/null; then
      sleep 0.5   # let the guest/host flush their final lines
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
