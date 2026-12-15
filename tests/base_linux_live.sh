#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_live.sh — LIVENESS (livever) under base-linux. Counterpart of
# live_regress (x86 microkernel): (A) a Caller blocked in Call whose server is KILLED
# mid-call gets CALL_PEER_DIED (not an eternal block); (B) a Call to an orphan
# endpoint returns CALL_TIMEOUT. Success = LIVE_OK (0x6390).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/live"
mkdir -p "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[live] building easyrt + manifest (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

build() { local src="$1" out="$2"
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" --extern manifest="$MRLIB" -o "$out" "$src"
}

echo "[live] building the REAL liveness server + callers"
build "$S/livever/src/srv.rs"  "$OUT/srv"
build "$S/livever/src/clia.rs" "$OUT/cla"
build "$S/livever/src/clib.rs" "$OUT/clb"

python3 - "$OUT/srv"  "$OUT/embed/bl_live_srv_img.rs" SRV <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/cla"  "$OUT/embed/bl_live_cla_img.rs" CLA <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/clb"  "$OUT/embed/bl_live_clb_img.rs" CLB <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
mkdir -p "$OUT/embed"
cp "$HERE/base_linux_live_launch.rs" "$OUT/embed/launch.rs"
build "$OUT/embed/launch.rs" "$OUT/launch"

echo "[live] running (peer-death + timeout liveness)"
set +e
timeout 30 $EMU_PREFIX "$OUT/launch" >"$OUT/live.out" 2>&1
rc=$?
set -e
tags=$(grep -oE "rdi=[0-9]+" "$OUT/live.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[live] tags: $tags"
if grep -qaE "rdi=25488\b" "$OUT/live.out" && ! grep -qaE "rdi=25503\b" "$OUT/live.out"; then
  cat "$OUT/live.out"
  echo "BASE_LINUX_LIVE_PASS (peer-death + timeout both returned, no eternal block)"
else
  echo "rc=$rc"; cat "$OUT/live.out"; echo "BASE_LINUX_LIVE_FAIL"; exit 1
fi
