#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_fsconcw.sh — CONCURRENT multi-client WRITE over the REAL minixfs,
# natively on Linux. Counterpart of fs_concw_regress (x86 microkernel): boot minixfs
# over a host-file block driver, spawn TWO clients that concurrently WRITE their OWN
# files, READ them back, verify byte-for-byte, 15 rounds each. A crossed/failed reply
# corrupts a write/read. Success = FSCONCW_OK (0x6380) from both clients.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/fsconcw"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

echo "[fsconcw] building easyrt + manifest (linux-gnu)"
( cd /tmp && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --manifest-path "$RT/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd /tmp && cargo build --manifest-path "$MB/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

IMG="$OUT/disk.img"
rm -f "$IMG"; dd if=/dev/zero of="$IMG" bs=1M count=8 status=none; mkfs.minix -1 -n 30 "$IMG" >/dev/null 2>&1
python3 - "$IMG" "$OUT/src/hostblk_image.rs" <<'PY'
import sys
p=sys.argv[1].encode()
open(sys.argv[2],"w").write("const HOSTBLK_IMAGE: &[u8] = &[" + ",".join(str(b) for b in p) + "];\n")
PY
cp "$HERE/base_linux_hostblk.rs" "$OUT/src/hostblk.rs"

build() { local src="$1" out="$2"; shift 2
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" "$@" -o "$out" "$src"
}

echo "[fsconcw] building hostblk + minixfs + two concurrent write clients"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/minixfs_rs/src/main.rs" "$OUT/minixfs" --extern manifest="$MRLIB"
build "$HERE/base_linux_fsconcw_client.rs" "$OUT/clientA"
build "$HERE/base_linux_fsconcw_client.rs" "$OUT/clientB" --cfg cwb

python3 - "$OUT/hostblk" "$OUT/embed/bl_fs_hostblk_img.rs" HOSTBLK <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/minixfs" "$OUT/embed/bl_fs_minixfs_img.rs" MINIXFS <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/clientA" "$OUT/embed/bl_fs_clienta_img.rs" CLIENTA <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/clientB" "$OUT/embed/bl_fs_clientb_img.rs" CLIENTB <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
cp "$HERE/base_linux_fsconcw_launch.rs" "$OUT/embed/launch.rs"
build "$OUT/embed/launch.rs" "$OUT/launch"

echo "[fsconcw] booting minixfs + TWO concurrent write clients (native)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/fsconcw.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 18
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/fsconcw.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[fsconcw] tags: $tags"
oks=$(grep -aoE "rdi=25472\b" "$OUT/fsconcw.out" | wc -l)  # FSCONCW_OK 0x6380
if [ "$oks" -ge 2 ] && ! grep -qaE "rdi=25475\b" "$OUT/fsconcw.out"; then
  echo "BASE_LINUX_FSCONCW_PASS ($oks concurrent writers, each 15 rounds write+readback byte-identical)"
else
  cat "$OUT/fsconcw.out"; echo "BASE_LINUX_FSCONCW_FAIL (oks=$oks)"; exit 1
fi
