#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_boot.sh — boot the REAL easyos system (init_rs + /etc/manifest)
# NATIVELY on Linux (direction 2). No VM, no QEMU, no KVM.
#
# This is not a component test: it builds the actual `init_rs` and two real
# services (echosrv/echocli from routever), packs them into an /etc/manifest with
# INLINE ELFs (initramfs-style, no block device), and boots:
#
#   launcher (this plays bootinit) -> spawns REAL init SUSPENDED, grants it the
#   manifest region + fs-open/ctl endpoints (SCM_RIGHTS), releases it ->
#   init reads /etc/manifest, spawns echosrv (provides=echo) + echocli
#   (wants=echo), routes the named "echo" session, starts both ->
#   echocli calls echosrv, echosrv replies -> CLI_OK.
#
# Success markers in the serial log:
#   EF01 init up, EF02 spawned N, EF07 routed named sessions, EF08 started all,
#   7162 echosrv served, 7174 echocli OK.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}"
mkdir -p "$OUT"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[boot] building easyrt (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" \
    cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"

echo "[boot] building manifest (linux-gnu, isolated)"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
[ -f "$MRLIB" ] || { echo "manifest rlib missing"; exit 1; }

build() { local src="$1" out="$2"; shift 2
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" "$@" -o "$out" "$src"
}

echo "[boot] building real init + services for linux-gnu"
build "$S/init_rs/src/main.rs" "$OUT/bl_init" --extern manifest="$MRLIB"
build "$S/routever/src/srv.rs" "$OUT/bl_srv"
build "$S/routever/src/cli.rs" "$OUT/bl_cli"

echo "[boot] generating IDL rpc (needs none for routever) + manifest with inline ELFs"
mkdir -p "$OUT/embed"
python3 - "$OUT/bl_init" "$OUT/embed/bl_init_img.rs" INIT_IMG <<'PY'
import sys
d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY
# Find mkmanifest.py (kernel testprog) anywhere reasonable.
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found (set EASY_KERNEL)"; exit 1; }
python3 "$MK" "$OUT/bl_manifest.bin" \
  "name=echosrv,elf=$OUT/bl_srv,persist=0,provides=echo" \
  "name=echocli,elf=$OUT/bl_cli,persist=0,wants=echo" >/dev/null
python3 - "$OUT/bl_manifest.bin" "$OUT/embed/bl_manifest_img.rs" MANIFEST <<'PY'
import sys
d=open(sys.argv[1],"rb").read()
open(sys.argv[2],"w").write("const %s: &[u8] = &[" % sys.argv[3] + ",".join(str(b) for b in d) + "];\n")
PY

echo "[boot] building launcher"
cp "$HERE/base_linux_boot_launch.rs" "$OUT/embed/bl_launch.rs"
build "$OUT/embed/bl_launch.rs" "$OUT/bl_launch"

echo "[boot] booting the real system (native, no VM)"
set +e
timeout 45 $EMU_PREFIX "$OUT/bl_launch" >"$OUT/bl.out" 2>&1
rc=$?
set -e
tags=$(grep -oE "rdi=[0-9]+" "$OUT/bl.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[boot] tags: $tags"
# init booted + routed + started, and the client's call completed (7174).
if grep -qaE "rdi=61191\b" "$OUT/bl.out" && \
   grep -qaE "rdi=61192\b" "$OUT/bl.out" && \
   grep -qaE "rdi=29044\b" "$OUT/bl.out"; then
  echo "BASE_LINUX_BOOT_PASS"
else
  echo "rc=$rc"; cat "$OUT/bl.out"; echo "BASE_LINUX_BOOT_FAIL"; exit 1
fi
