#!/usr/bin/env bash
# name_regress.sh — named-service-registry test. Boots namever (root task): a
# nameserver + a provider that publishes "echo" + a resolver that looks "echo" up
# BY NAME, receives a capability to the provider's endpoint, and calls it. This
# proves generic service discovery (Fuchsia NameLookup / Genode routing) — the
# resolver never learns the provider's endpoint id. Success = NAME_OK (0x6340).
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/namereg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W"
# Rebuild namever + embedded ns/prov/res so the test never runs stale ELFs.
( cd "$S" \
  && cargo build --release --offline -p namever --bin nameserver >/dev/null 2>&1 && cp -f "$TGT/nameserver" namever/src/ns.elf \
  && cargo build --release --offline -p namever --bin namever_p >/dev/null 2>&1 && cp -f "$TGT/namever_p" namever/src/prov.elf \
  && cargo build --release --offline -p namever --bin namever_r >/dev/null 2>&1 && cp -f "$TGT/namever_r" namever/src/res.elf \
  && cargo build --release --offline -p namever --bin namever >/dev/null 2>&1 && cp -f "$TGT/namever" "$U/namever.elf" )
strip -s -o "$W/namever.elf" "$TGT/namever"
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" "$W/serial.log" 20 "rdi=25408|rdi=25423" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 512M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -initrd "$W/namever.elf" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
up=has(0x6350); ok=has(0x6340); bad=has(0x634F)
reg=has(0x6310); res=has(0x6320); resolved=has(0x6376)
print(f"name: up={up} registered={reg} resolved={res} resolver_ok={resolved} ok={ok} bad={bad}")
good=up and ok and not bad
print("SEQ: NAME_ALL_PASS" if good else "SEQ: FAIL")
sys.exit(0 if good else 1)
PY
