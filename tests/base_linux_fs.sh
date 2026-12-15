#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_fs.sh — run the REAL minix filesystem server NATIVELY on Linux, backed
# by a HOST FILE through a host-block driver (no virtio, no VM, no KVM).
#
# Architecture (mirrors the microkernel's bootinit wiring, all unmodified server code):
#   hostblk_rs  : a block driver that speaks the EXACT virtio_blk sector protocol
#                 (blk-req/blk-rep + the blk-data shared page) from a host file.
#   minixfs_rs  : the REAL minix fs server, UNMODIFIED — it mounts the minix image
#                 by reading it through hostblk, then serves fs sessions.
#   the client  : opens a real FsSession on minixfs (SCM_RIGHTS capability handshake).
#
# Success = BASE_LINUX_FS_PASS: minixfs mounts (reads superblock+metadata via hostblk
# with NO mount error), the hostblk driver served block I/O, and a real fs client
# opened a session on the server.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/fs"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

echo "[fs] building easyrt + manifest (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

# 1) The host minix image.
IMG="$OUT/disk.img"
rm -f "$IMG"; dd if=/dev/zero of="$IMG" bs=1M count=8 status=none; mkfs.minix -1 -n 30 "$IMG" >/dev/null 2>&1

# 2) hostblk needs the image path baked in (a build-time include).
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

echo "[fs] building hostblk + the REAL minixfs + client for linux-gnu"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/minixfs_rs/src/main.rs" "$OUT/minixfs" --extern manifest="$MRLIB"
build "$HERE/base_linux_fs_client.rs" "$OUT/client"

echo "[fs] embedding images + building launcher"
python3 - "$OUT/hostblk" "$OUT/embed/bl_fs_hostblk_img.rs" HOSTBLK <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/minixfs" "$OUT/embed/bl_fs_minixfs_img.rs" MINIXFS <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
python3 - "$OUT/client" "$OUT/embed/bl_fs_client_img.rs" CLIENT <<'PY'
import sys; d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
cp "$HERE/base_linux_fs_launch.rs" "$OUT/embed/launch.rs"
build "$OUT/embed/launch.rs" "$OUT/launch"

echo "[fs] booting the REAL minixfs over a host-file block driver (native)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/fs.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 18
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/fs.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[fs] tags: $tags"
# Authoritative proof is the client's FULL round-trip: it opened a session, WROTE
# /nwrite.bin and READ it back byte-for-byte (0xb00f) over minixfs on the host-file
# block driver — impossible unless minixfs mounted and served. No 0x7fad BAD.
# (minixfs also logs 0x7f01 UP, but under qemu-user serial interleaving from the 3
# concurrent processes can drop that single banner byte-stream; 0xb00f is the real
# end-to-end evidence, so we assert on it and treat 0x7f01 as informational.)
if ! grep -qaE "rdi=32685\b" "$OUT/fs.out" && grep -qaE "rdi=45071\b" "$OUT/fs.out"; then
  echo "BASE_LINUX_FS_PASS (minixfs mounted via host-file block device; client WROTE + READ BACK a file)"
else
  cat "$OUT/fs.out"; echo "BASE_LINUX_FS_FAIL"; exit 1
fi
