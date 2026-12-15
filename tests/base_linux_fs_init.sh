#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_fs_init.sh — boot the REAL easyos init (/etc/manifest) that SPAWNS the
# block driver + minix filesystem server + a client, all natively on Linux, then the
# client WRITES and READS BACK a file. This is the reviewer's requirement: the fs
# chain driven by REAL init reading /etc/manifest (not a bootinit-impersonating
# launcher).
#
# Manifest wiring (all via init's name routing + one shared DMA page):
#   hostblk : provides blk-req ; wants blk-rep ; ifaces blk-data-rw
#   minixfs : wants blk-req ; provides blk-rep, fs-open ; ifaces blk-data-rw
#   client  : wants fs-open
# init mints the blk-data shared page (BLK_DATA_RW) and grants it to both; it mints
# one endpoint per provided name and grants provider RECV / consumer SEND.
#
# Success = BASE_LINUX_FS_INIT_PASS: init spawned the 3 services, the client wrote
# /nwrite.bin and read it back byte-for-byte (0xb00f).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/fsinit"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

echo "[fsinit] building easyrt + manifest (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

IMG="$OUT/disk.img"; rm -f "$IMG"; dd if=/dev/zero of="$IMG" bs=1M count=8 status=none; mkfs.minix -1 -n 30 "$IMG" >/dev/null 2>&1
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

echo "[fsinit] building real init + hostblk + real minixfs + client for linux-gnu"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/minixfs_rs/src/main.rs" "$OUT/minixfs" --extern manifest="$MRLIB"
build "$HERE/base_linux_fs_client.rs" "$OUT/client"

echo "[fsinit] packing /etc/manifest with INLINE ELFs (hostblk, minixfs, client)"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found (set EASY_KERNEL)"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostblk,elf=$OUT/hostblk,persist=1,ifaces=blk-data-rw,provides=blk-req,wants=blk-rep" \
  "name=minixfs,elf=$OUT/minixfs,persist=1,ifaces=blk-data-rw,provides=blk-rep,fs-open,wants=blk-req" \
  "name=client,elf=$OUT/client,persist=0,wants=fs-open" >/dev/null

echo "[fsinit] embedding init + manifest + building the launcher"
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

echo "[fsinit] booting REAL init -> hostblk + minixfs + client (native, no VM)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 18
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[fsinit] tags: $tags"
# init booted its children (0xef02/07/08), client wrote+readback OK (0xb00f).
if grep -qaE "rdi=(257794|61186)\\b" "$OUT/run.out" && \
   grep -qaE "rdi=61191\\b" "$OUT/run.out" && \
   grep -qaE "rdi=45071\\b" "$OUT/run.out"; then
  echo "BASE_LINUX_FS_INIT_PASS (real init spawned blk+fs+client; client WROTE+READ BACK a file)"
else
  cat "$OUT/run.out"; echo "BASE_LINUX_FS_INIT_FAIL"; exit 1
fi
