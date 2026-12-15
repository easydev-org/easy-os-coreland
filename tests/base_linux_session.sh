#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_session.sh — the per-client SESSION framework (sessionver) under the
# base-linux backend. Counterpart of session_regress (x86 microkernel): ONE server
# + TWO concurrent clients, each opening its OWN session and seeing only its OWN
# counter (inc x3 -> 3, dec -> 2, get -> 2). Proves per-client session isolation.
# Success = SESSION_OK (0x6340) with no BAD.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/session"
mkdir -p "$OUT"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[session] building easyrt (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" \
    cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"

echo "[session] building manifest (linux-gnu, isolated)"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
[ -f "$MRLIB" ] || { echo "manifest rlib missing"; exit 1; }

build() { local src="$1" out="$2"
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" --extern manifest="$MRLIB" -o "$out" "$src"
}

echo "[session] building the REAL session server + client (linux-gnu)"
build "$S/sessionver/src/srv.rs" "$OUT/srv"
build "$S/sessionver/src/cli.rs" "$OUT/cli"

echo "[session] embedding children into sessionver root"
cp -f "$OUT/srv" "$S/sessionver/src/srv.elf"
cp -f "$OUT/cli" "$S/sessionver/src/cli.elf"
build "$S/sessionver/src/main.rs" "$OUT/sessionver"
( cd "$S" && git checkout -- sessionver/src/srv.elf sessionver/src/cli.elf 2>/dev/null || true )

echo "[session] running (server + 2 concurrent per-client sessions)"
set +e
timeout 30 $EMU_PREFIX "$OUT/sessionver" >"$OUT/session.out" 2>&1
rc=$?
set -e
tags=$(grep -oE "rdi=[0-9]+" "$OUT/session.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[session] tags: $tags"
# launch + SESSION_OK (6340) present, no BAD (634F).
if grep -qaE "rdi=25408\b" "$OUT/session.out" && ! grep -qaE "rdi=25423\b" "$OUT/session.out"; then
  cat "$OUT/session.out"
  echo "BASE_LINUX_SESSION_PASS (2 clients, isolated per-client counters 1,2,3,2,2)"
else
  echo "rc=$rc"; cat "$OUT/session.out"; echo "BASE_LINUX_SESSION_FAIL"; exit 1
fi
