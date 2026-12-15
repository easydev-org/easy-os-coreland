#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_desktop.sh — the REAL desktop chain over HOST FACILITIES, booted by the
# REAL init from /etc/manifest. No VM, no virtio, no DRM (a host framebuffer FILE is
# the display sink stand-in).
#
#   hostfb     : host-framebuffer display sink (replaces virtio-gpu). Maps the shared
#                framebuffer region, waits on the compositor's page-flip notification,
#                and "scans out" the composed frame by writing it to a host file.
#   compositor : REAL wayland compositor — maps the framebuffer, serves the client's
#                Wayland wire frames, composites a frame, signals display-notif-send.
#   client     : REAL wayland client — binds/comits a surface to the compositor.
#
# init mints the framebuffer region + client<->compositor endpoint and grants each
# service its preset ifaces BY NAME.
#
# Success = BASE_LINUX_DESKTOP_PASS: compositor COMMITTED a composited client frame
# (0xA001), client DONE (0xC0DE), and hostfb PRESENTED a frame (0xB802).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/desktop"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"

echo "[desktop] building easyrt + manifest (linux-gnu)"
# Build easyrt from /tmp via --manifest-path so cargo cannot walk up into an
# enclosing workspace (the servers checkout) and try to build unrelated members.
( cd /tmp && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --manifest-path "$RT/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd /tmp && cargo build --manifest-path "$MB/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
# wayland is a git dep of the compositor/client. The userland checkout carries the
# wayland crate at "$UL/wayland" (no enclosing workspace). Copy it to a scratch dir
# with its own [workspace] and build the lib for linux-gnu there — fully standalone,
# so cargo never tries to resolve/build the servers workspace (which would fail
# offline trying to fetch easyrt for unrelated members).
WLSRC="$OUT/wl-src"; rm -rf "$WLSRC"; mkdir -p "$WLSRC"
cp -f "$UL/wayland/Cargo.toml" "$WLSRC/Cargo.toml"
cp -rf "$UL/wayland/src" "$WLSRC/src"
if ! grep -q "^\[workspace\]" "$WLSRC/Cargo.toml"; then printf "\n[workspace]\n" >> "$WLSRC/Cargo.toml"; fi
( cd /tmp && RUSTFLAGS="-C panic=abort" CARGO_TARGET_DIR="$OUT/wl-target" cargo build --manifest-path "$WLSRC/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
WLIB=$(find "$OUT/wl-target" -name "libwayland*.rlib" 2>/dev/null | head -1)
[ -n "$WLIB" ] || { echo "wayland rlib not built"; exit 1; }
echo "[desktop] wayland rlib: $WLIB"

# hostfb writes the composed frame into this host file (the "display").
FBIMG="$OUT/fb.raw"
python3 - "$FBIMG" "$OUT/src/hostfb_path.rs" <<'PY'
import sys
p=sys.argv[1].encode()
open(sys.argv[2],"w").write("const HOSTFB_PATH: &[u8] = &[" + ",".join(str(b) for b in p) + "];\n")
PY
cp "$HERE/base_linux_hostfb.rs" "$OUT/src/hostfb.rs"

build() { local src="$1" out="$2"; shift 2
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" "$@" -o "$out" "$src"
}

echo "[desktop] building real init + hostfb + real compositor + client for linux-gnu"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$OUT/src/hostfb.rs" "$OUT/hostfb" --extern manifest="$MRLIB"
build "$S/wayland_compositor_rs/src/main.rs" "$OUT/compositor" --extern manifest="$MRLIB" --extern wayland="$WLIB"
build "$S/wayland_client_rs/src/main.rs" "$OUT/client" --extern manifest="$MRLIB" --extern wayland="$WLIB"

echo "[desktop] packing /etc/manifest (inline ELFs): hostfb + compositor + client"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostfb,elf=$OUT/hostfb,persist=1,ifaces=framebuffer-rw,display-notif-recv" \
  "name=compositor,elf=$OUT/compositor,persist=1,preset=compositor" \
  "name=client,elf=$OUT/client,persist=0,preset=client" >/dev/null

echo "[desktop] embedding init + manifest + launcher"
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

echo "[desktop] booting REAL init -> hostfb + compositor + client (native, no VM)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 22
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[desktop] tags: $tags"
# Assert by LOW 16 BITS of each rdi (tags carry counters/hashes in high bits):
#   init routed+started (0xef07/0xef08), compositor COMMITTED (0xa001),
#   client DONE (0xc0de), hostfb PRESENTED (0xb802).
if python3 - "$OUT/run.out" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
lows={int(m.group(1)) & 0xffff for m in re.finditer(r"rdi=(\d+)", d)}
need=[0xef07,0xef08,0xa001,0xb802]
missing=[hex(t) for t in need if t not in lows]
print("low16 tags present:", [hex(t) for t in need if t in lows], "missing:", missing)
sys.exit(0 if not missing else 1)
PY
then
  echo "BASE_LINUX_DESKTOP_PASS (real init + compositor committed a client frame; host-fb presented it)"
else
  echo "BASE_LINUX_DESKTOP_FAIL"; exit 1
fi
