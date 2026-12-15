#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_sqfs.sh — run the REAL sqfs_rs (read-only squashfs v4 server) natively
# over the host-file block driver, booted by the REAL init from /etc/manifest, with a
# client that opens the fs session and READS a file from the squashfs image.
#
# Wiring (init name-routing + the shared blk-data page, identical to the minixfs chain):
#   hostblk : provides blk-req, wants blk-rep, ifaces blk-data-rw
#   sqfs    : wants blk-req, provides blk-rep + fs-open, ifaces blk-data-rw
#   client  : wants fs-open
#
# Success = BASE_LINUX_SQFS_PASS: init spawned the services, sqfs PARSED the image, and
# the client read /hello.txt byte-for-byte (0xb10f).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/sqfs"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mksquashfs >/dev/null || { echo "SKIP: mksquashfs missing"; exit 0; }

echo "[sqfs] building easyrt + manifest (linux-gnu)"
( cd /tmp && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --manifest-path "$RT/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd /tmp && cargo build --manifest-path "$MB/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
# sqfs decompresses gzip via miniz_oxide (a foreign git dep). Prefer the rlib the
# servers workspace build already produced for linux-gnu; else build the miniz_oxide
# SUBCRATE standalone from its git checkout in a scratch dir (minimal Cargo.toml,
# only the adler2 registry dep, which is in the local cargo cache).
MZ=$(find "$S/target/$TGT" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
MZDEP=$(dirname "$(find "$S/target/$TGT" -name "libadler2*.rlib" 2>/dev/null | head -1)")
if [ -z "$MZ" ]; then
  MZSRC=$(ls -d "$HOME"/.cargo/git/checkouts/miniz_oxide-*/*/miniz_oxide 2>/dev/null | head -1)
  [ -n "$MZSRC" ] || { echo "miniz_oxide source not found"; exit 1; }
  MZB="$OUT/mz-build"; rm -rf "$MZB"; mkdir -p "$MZB"
  cp -f "$MZSRC/Cargo.toml" "$MZB/Cargo.toml"; cp -rf "$MZSRC/src" "$MZB/src"
  python3 "$HERE/miniz_rlib.py" "$MZB/Cargo.toml"
  ( cd /tmp && RUSTFLAGS="-C panic=abort" CARGO_TARGET_DIR="$OUT/mz-target" \
      cargo build --manifest-path "$MZB/Cargo.toml" --target $TGT --offline 2>&1 | grep -iE "^error|error\\[" && exit 1 || true )
  MZ=$(find "$OUT/mz-target" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
  MZDEP=$(dirname "$(find "$OUT/mz-target" -name "libadler2*.rlib" 2>/dev/null | head -1)")
fi
[ -n "$MZ" ] || { echo "miniz_oxide rlib not built"; exit 1; }
echo "[sqfs] miniz_oxide rlib: $MZ"# Build a real squashfs image with a known file.
IMG="$OUT/disk.sqfs"; rm -rf "$OUT/root"; mkdir -p "$OUT/root"
printf "hello from squashfs\n" > "$OUT/root/hello.txt"
printf "second file\n" > "$OUT/root/other.txt"
mksquashfs "$OUT/root" "$IMG" -noappend -comp gzip -b 131072 >/dev/null 2>&1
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

echo "[sqfs] building real init + hostblk + real sqfs + client for linux-gnu"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/sqfs_rs/src/main.rs" "$OUT/sqfs" --extern manifest="$MRLIB" --extern miniz_oxide="$MZ" -L "$MZDEP"
build "$HERE/base_linux_sqfs_client.rs" "$OUT/client"

echo "[sqfs] packing /etc/manifest (inline ELFs): hostblk + sqfs + client"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostblk,elf=$OUT/hostblk,persist=1,ifaces=blk-data-rw,provides=blk-req,wants=blk-rep" \
  "name=sqfs,elf=$OUT/sqfs,persist=1,ifaces=blk-data-rw,provides=blk-rep,fs-open,wants=blk-req" \
  "name=client,elf=$OUT/client,persist=0,wants=fs-open" >/dev/null

echo "[sqfs] embedding init + manifest + launcher"
python3 - "$OUT/init" "$OUT/embed/bl_init_img.rs" INIT_IMG <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/manifest.bin" "$OUT/embed/bl_manifest_img.rs" MANIFEST <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
cp "$HERE/base_linux_boot_launch.rs" "$OUT/embed/launch.rs"
build "$OUT/embed/launch.rs" "$OUT/launch"

echo "[sqfs] booting REAL init -> hostblk + sqfs + client (native, no VM)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 18
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[sqfs] tags: $tags"
# init booted (ef07/08); sqfs PARSED; client read /hello.txt OK (0xb10f).
if grep -qaE "rdi=61191\\b" "$OUT/run.out" && \
   grep -qaE "rdi=28674\\b" "$OUT/run.out" && \
   grep -qaE "rdi=45327\\b" "$OUT/run.out"; then
  echo "BASE_LINUX_SQFS_PASS (real init + sqfs over host-file blk; client READ a file from squashfs)"
else
  cat "$OUT/run.out"; echo "BASE_LINUX_SQFS_FAIL"; exit 1
fi
