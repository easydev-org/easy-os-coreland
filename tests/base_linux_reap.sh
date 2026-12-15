#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_reap.sh — crashed-client SESSION REAPING (reapver) under base-linux.
# Counterpart of reap_regress (x86 microkernel): N>MAX_SESSIONS clients each open a
# session, RPC once, then die WITHOUT CLOSE. The server's accept() reaps dead
# clients (reap_dead -> kill(pid,0) liveness in base-linux), so the session table
# never fills and every cycle is served. Success = REAP_PASS (0x71A9).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/reap"
mkdir -p "$OUT"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[reap] building easyrt (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" \
    cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"

echo "[reap] building manifest (linux-gnu, isolated)"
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

echo "[reap] building the REAL reaping server + crash client (linux-gnu)"
build "$S/reapver/src/srv.rs" "$OUT/srv"
build "$S/reapver/src/cli.rs" "$OUT/cli"

echo "[reap] embedding children into reapver root"
cp -f "$OUT/srv" "$S/reapver/src/srv.elf"
cp -f "$OUT/cli" "$S/reapver/src/cli.elf"
build "$S/reapver/src/main.rs" "$OUT/reapver"
( cd "$S" && git checkout -- reapver/src/srv.elf reapver/src/cli.elf 2>/dev/null || true )

echo "[reap] running (20 crash-and-open cycles > MAX_SESSIONS)"
set +e
timeout 40 $EMU_PREFIX "$OUT/reapver" >"$OUT/reap.out" 2>&1
rc=$?
set -e
tags=$(grep -oE "rdi=[0-9]+" "$OUT/reap.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[reap] tags: $tags"
if grep -qaE "rdi=29105\b" "$OUT/reap.out" && ! grep -qaE "rdi=29119\b" "$OUT/reap.out"; then
  cat "$OUT/reap.out"
  echo "BASE_LINUX_REAP_PASS (crashed clients reaped; >MAX_SESSIONS cycles all served)"
else
  echo "rc=$rc"; cat "$OUT/reap.out"; echo "BASE_LINUX_REAP_FAIL"; exit 1
fi
