#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_a4.sh — run the REAL calcserver NATIVELY on Linux (base-linux A4).
#
# Builds the actual, unmodified calcserver_rs source for $TGT
# (it uses `easyrt::easy_entry!(main)`, a no-op on the kernel), spawns it as a
# separate Linux process via easyrt's memfd+execveat `spawn`, and drives the REAL
# typed IDL RPC (add(20,22)=42, mul(6,7)=42). No VM, no QEMU, no KVM.
#
# This is the capstone for direction 2: product-server *logic* runs on Linux.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
# Locate the userland root (easyrt + manifest + idl). Prefer EASY_USERLAND; else
# the standard build/deps/easy-os-servers layout.
if [ -n "${EASY_USERLAND:-}" ]; then
  UL="$(cd "$EASY_USERLAND" && pwd)"
else
  UL="$(cd "$S/../../.." && pwd)"
fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}"
mkdir -p "$OUT"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"

[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[A4] building easyrt (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" \
    cargo build --target $TGT --offline 2>&1 \
    | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"

echo "[A4] building manifest (linux-gnu)"
# Build manifest in isolation: in CI it lives under a checkout that has a
# [workspace] (the servers repo), so a bare `cargo build` there errors "believes
# it's in a workspace when it's not". Copy it to a scratch dir with [workspace].
MB="$OUT/manifest-build"
rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"
cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 \
    | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
[ -f "$MRLIB" ] || { echo "manifest rlib missing"; exit 1; }

# calcserver includes "../../build/calc_rpc.rs"; mirror that layout in a temp dir.
echo "[A4] generating calc_rpc.rs from IDL"
mkdir -p "$S/build" "$OUT/calc/calcserver_rs/src" "$OUT/calc/build"
for idl in "$UL"/idl/*.idl; do
  [ -f "$idl" ] || continue
  b="$(basename "$idl" .idl)"
  python3 "$UL/idl/idlgen.py" "$idl" "$S/build/${b}_rpc.rs" >/dev/null 2>&1 || true
done
cp "$S/build/calc_rpc.rs" "$OUT/calc/build/calc_rpc.rs"
cp "$S/calcserver_rs/src/main.rs" "$OUT/calc/calcserver_rs/src/main.rs"

echo "[A4] building the REAL calcserver for linux-gnu"
rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
  -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
  --extern easyrt="$LIB" --extern manifest="$MRLIB" \
  -o "$OUT/calcserver_linux" "$OUT/calc/calcserver_rs/src/main.rs"

echo "[A4] building launcher (embeds the calcserver image)"
python3 - "$OUT/calcserver_linux" "$OUT/a4_calcserver_img.rs" <<'PY'
import sys
d = open(sys.argv[1], "rb").read()
open(sys.argv[2], "w").write("const CALC_SERVER: &[u8] = &[" + ",".join(str(b) for b in d) + "];\n")
PY
cp "$HERE/base_linux_a4_launch.rs" "$OUT/a4_launch.rs"
rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
  -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
  --extern easyrt="$LIB" -o "$OUT/a4" "$OUT/a4_launch.rs"

echo "[A4] running (real calcserver as a native Linux process)"
set +e
timeout 20 $EMU_PREFIX "$OUT/a4" >"$OUT/a4.out" 2>&1
rc=$?
set -e
# pass tag = 0xA00008 = 10485768
if grep -qaE "rdi=10485768\b" "$OUT/a4.out" && [ "$rc" -eq 0 ]; then
  cat "$OUT/a4.out"
  echo "BASELINUX_A4_PASS"
else
  echo "rc=$rc"; cat "$OUT/a4.out"; echo "BASELINUX_A4_FAIL"; exit 1
fi
