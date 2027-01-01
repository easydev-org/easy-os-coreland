#!/usr/bin/env bash
# perf_bench.sh — P2-6 performance baseline + regression matrix.
#
# Collects:
#   * build time (kernel release build, coreland workspace release build);
#   * QEMU x86_64 boot-to-"spawning done" time and the IPC Call+Reply latency
#     measured by tests/dynprobe (`ipc bench n=2000 ... ns_per_op=...`);
#   * the QEMU integration result (QEMU_INTEGRATION_PASS) and arch smoke
#     results for aarch64/riscv64 when QEMU is available.
#
# Output: a baseline block appended to $OUT (default PLAN.md next to the repo)
# and printed to stdout. Env: EASY_KERNEL, CORE_QEMU_OUT, PERF_SKIP_ARCH=1.
set -uo pipefail
export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$ROOT/../easy-os-kernel" && pwd)}"
OUT="${CORE_QEMU_OUT:-$HOME/tmp/perf-bench}"
mkdir -p "$OUT"

now_ms() { date +%s%3N; }

echo "[perf] build kernel ($K)"
t0=$(now_ms)
( cd "$K" && bash build.sh >/dev/null 2>&1 )
t1=$(now_ms); KERNEL_BUILD_MS=$((t1 - t0))

echo "[perf] build coreland workspace"
t0=$(now_ms)
( cd "$ROOT" && cargo build --release --offline --target x86_64-unknown-none >/dev/null 2>&1 )
t1=$(now_ms); CORE_BUILD_MS=$((t1 - t0))

echo "[perf] QEMU x86_64 integration (boot + IPC bench)"
t0=$(now_ms)
CORE_QEMU_OUT="$OUT/qemu" timeout 900 bash "$ROOT/tests/run_qemu.sh" > "$OUT/run_qemu.log" 2>&1
QRC=$?
t1=$(now_ms); QEMU_MS=$((t1 - t0))
SER="$OUT/qemu/serial.log"
BOOT_MS=$(tr -d '\r' < "$SER" 2>/dev/null | grep -a -n 'spawning done' | head -1 | cut -d: -f1)
IPC_LINE=$(tr -d '\r' < "$SER" 2>/dev/null | grep -a 'ipc bench' | tail -1 | sed 's/\r//g')
IPC_NS=$(echo "$IPC_LINE" | sed -n 's/.*ns_per_op=\([0-9]*\).*/\1/p')
IPC_LINE=$(echo "$IPC_LINE" | sed 's/\[dynpobe\]/[dynprobe]/')
PASS=$(grep -ac 'QEMU_INTEGRATION_PASS' "$OUT/run_qemu.log" || true)

ARCH_RESULTS=""
if [ "${PERF_SKIP_ARCH:-0}" != "1" ]; then
  for a in aarch64 riscv64; do
    if command -v "qemu-system-$a" >/dev/null 2>&1; then
      echo "[perf] QEMU $a arch smoke"
      CORE_QEMU_OUT="$OUT/arch-$a" timeout 600 bash "$ROOT/tests/run_qemu_arch.sh" "$a" > "$OUT/arch-$a.log" 2>&1
      rc=$?
      if [ $rc -eq 0 ] && grep -aq 'ARCHPROBE_OK' "$OUT/arch-$a/serial.log" 2>/dev/null; then
        ARCH_RESULTS="$ARCH_RESULTS $a=pass"
      else
        ARCH_RESULTS="$ARCH_RESULTS $a=fail(rc=$rc)"
      fi
    else
      ARCH_RESULTS="$ARCH_RESULTS $a=skipped"
    fi
  done
fi

REPORT="$OUT/perf-report.txt"
{
  echo "perf_bench $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "  kernel_build_ms=$KERNEL_BUILD_MS coreland_build_ms=$CORE_BUILD_MS"
  echo "  qemu_x86_64_run_ms=$QEMU_MS qemu_rc=$QRC integration_pass=$PASS"
  echo "  boot_line=$BOOT_MS $IPC_LINE"
  echo "  ipc_ns_per_op=${IPC_NS:-n/a}"
  echo "  arch:${ARCH_RESULTS:- none}"
} | tee "$REPORT"

if [ "${PERF_APPEND:-0}" = "1" ]; then
  cat "$REPORT" >> "$ROOT/../PERF-BASELINE.md"
fi
[ "$QRC" = "0" ] && [ "${PASS:-0}" -ge 1 ]
