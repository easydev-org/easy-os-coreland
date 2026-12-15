#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_fsconc.sh — CONCURRENT multi-client fs reads over the REAL sqfs server,
# natively on Linux. Counterpart of fs_conc_regress (x86 microkernel): boot REAL
# init -> hostblk + sqfs + TWO concurrent clients, each opening its OWN fs session
# and re-reading a set of files 25x requiring byte-identical (len,fnv) every pass.
# If replies crossed between the two concurrent clients, a pass would mismatch.
# Success = FSCONC_OK (0x635A) from both clients.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/fsconc"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mksquashfs >/dev/null || { echo "SKIP: mksquashfs missing"; exit 0; }

echo "[fsconc] building easyrt + manifest (linux-gnu)"
( cd /tmp && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --manifest-path "$RT/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd /tmp && cargo build --manifest-path "$MB/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
MZ=$(find "$S/target/$TGT" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
MZDEP=$(dirname "$(find "$S/target/$TGT" -name "libadler2*.rlib" 2>/dev/null | head -1)")
if [ -z "$MZ" ]; then
  MZSRC=$(ls -d "$HOME"/.cargo/git/checkouts/miniz_oxide-*/*/miniz_oxide 2>/dev/null | head -1)
  [ -n "$MZSRC" ] || { echo "miniz_oxide source not found"; exit 1; }
  MZB="$OUT/mz-build"; rm -rf "$MZB"; mkdir -p "$MZB"
  cp -f "$MZSRC/Cargo.toml" "$MZB/Cargo.toml"; cp -rf "$MZSRC/src" "$MZB/src"
  python3 "$HERE/miniz_rlib.py" "$MZB/Cargo.toml"
  ( cd /tmp && RUSTFLAGS="-C panic=abort" CARGO_TARGET_DIR="$OUT/mz-target" \
      cargo build --manifest-path "$MZB/Cargo.toml" --target $TGT --offline 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
  MZ=$(find "$OUT/mz-target" -name "libminiz_oxide.rlib" 2>/dev/null | head -1)
  MZDEP=$(dirname "$(find "$OUT/mz-target" -name "libadler2*.rlib" 2>/dev/null | head -1)")
fi
[ -n "$MZ" ] || { echo "miniz_oxide rlib not built"; exit 1; }

# Build a squashfs image containing the files the concurrency client re-reads.
IMG="$OUT/disk.sqfs"; rm -rf "$OUT/root"; mkdir -p "$OUT/root"
printf "hello\n" > "$OUT/root/small.txt"
python3 - "$OUT/root" <<'PY'
import sys, os
d=sys.argv[1]
open(os.path.join(d,"frag.txt"),"wb").write(bytes((i*5+1)&0xff for i in range(3000)))
open(os.path.join(d,"direct7k.bin"),"wb").write(bytes((i*7+3)&0xff for i in range(7168)))
open(os.path.join(d,"multi.bin"),"wb").write(bytes((i*11+7)&0xff for i in range(65536)))
PY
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

echo "[fsconc] building init + hostblk + sqfs + two concurrent clients"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/sqfs_rs/src/main.rs" "$OUT/sqfs" --extern manifest="$MRLIB" --extern miniz_oxide="$MZ" -L "$MZDEP"
build "$HERE/base_linux_fsconc_client.rs" "$OUT/clientA"
build "$HERE/base_linux_fsconc_client.rs" "$OUT/clientB"

echo "[fsconc] packing /etc/manifest: hostblk + sqfs + clientA + clientB (both want fs-open)"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostblk,elf=$OUT/hostblk,persist=1,ifaces=blk-data-rw,provides=blk-req,wants=blk-rep" \
  "name=sqfs,elf=$OUT/sqfs,persist=1,ifaces=blk-data-rw,provides=blk-rep,fs-open,wants=blk-req" \
  "name=ca,elf=$OUT/clientA,persist=0,wants=fs-open" \
  "name=cb,elf=$OUT/clientB,persist=0,wants=fs-open" >/dev/null

echo "[fsconc] embedding init + manifest + launcher"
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

echo "[fsconc] booting REAL init -> hostblk + sqfs + TWO concurrent clients"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 22
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[fsconc] tags: $tags"
# Count FSCONC_OK (0x635A=25434): both concurrent clients must report it; no BAD (0x635B).
oks=$(grep -aoE "rdi=25434\b" "$OUT/run.out" | wc -l)
if [ "$oks" -ge 2 ] && ! grep -qaE "rdi=25435\b" "$OUT/run.out"; then
  echo "BASE_LINUX_FSCONC_PASS ($oks concurrent clients each read 25x byte-identically, no crossed replies)"
else
  cat "$OUT/run.out"; echo "BASE_LINUX_FSCONC_FAIL (oks=$oks)"; exit 1
fi
