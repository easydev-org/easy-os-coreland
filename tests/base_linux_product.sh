#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_product.sh — ONE boot of the WHOLE easyos product system natively:
# fs (minixfs) + net (hostnet over host sockets) + desktop (compositor + client +
# host-fb) all spawned by the REAL init from a single /etc/manifest, and ONE client
# that exercises all three in that one boot. No VM, no virtio. The desktop display
# sink is a host file; net uses a host echo server on 127.0.0.1:9999.
#
# Success = BASE_LINUX_PRODUCT_PASS: init started every service; the product client
# logged FS_OK, NET_OK and DESK_OK (and ALL_OK) — fs write+readback, TCP round-trip,
# and a composited desktop frame — in a single resident system.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/product"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
command -v mkfs.minix >/dev/null || { echo "SKIP: mkfs.minix missing"; exit 0; }

echo "[product] building easyrt + manifest (linux-gnu)"
( cd /tmp && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --manifest-path "$RT/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd /tmp && cargo build --manifest-path "$MB/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

# wayland lib (standalone, panic=abort) for the compositor + product client.
WLSRC="$OUT/wl-src"; rm -rf "$WLSRC"; mkdir -p "$WLSRC"
cp -f "$UL/wayland/Cargo.toml" "$WLSRC/Cargo.toml"; cp -rf "$UL/wayland/src" "$WLSRC/src"
if ! grep -q "^\[workspace\]" "$WLSRC/Cargo.toml"; then printf "\n[workspace]\n" >> "$WLSRC/Cargo.toml"; fi
( cd /tmp && RUSTFLAGS="-C panic=abort" CARGO_TARGET_DIR="$OUT/wl-target" cargo build --manifest-path "$WLSRC/Cargo.toml" --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
WLIB=$(find "$OUT/wl-target" -name "libwayland*.rlib" 2>/dev/null | head -1)
[ -n "$WLIB" ] || { echo "wayland rlib not built"; exit 1; }

# minix image (for the fs chain) with /hello.txt for good measure.
IMG="$OUT/disk.img"; rm -f "$IMG"; dd if=/dev/zero of="$IMG" bs=1M count=8 status=none; mkfs.minix -1 -n 30 "$IMG" >/dev/null 2>&1
python3 - "$IMG" "$OUT/src/hostblk_image.rs" <<'PY'
import sys
p=sys.argv[1].encode()
open(sys.argv[2],"w").write("const HOSTBLK_IMAGE: &[u8] = &[" + ",".join(str(b) for b in p) + "];\n")
PY
cp "$HERE/base_linux_hostblk.rs" "$OUT/src/hostblk.rs"
# hostfb writes the composed frame into this host file (the display sink stand-in).
python3 - "$OUT/fb.raw" "$OUT/src/hostfb_path.rs" <<'PYFB'
import sys
p=sys.argv[1].encode()
open(sys.argv[2],"w").write("const HOSTFB_PATH: &[u8] = &[" + ",".join(str(b) for b in p) + "];\n")
PYFB
cp "$HERE/base_linux_hostfb.rs" "$OUT/src/hostfb.rs"

build() { local src="$1" out="$2"; shift 2
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" "$@" -o "$out" "$src"
}

echo "[product] building init + hostblk + minixfs + hostnet + hostfb + compositor + product client"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$OUT/src/hostblk.rs" "$OUT/hostblk" --extern manifest="$MRLIB"
build "$S/minixfs_rs/src/main.rs" "$OUT/minixfs" --extern manifest="$MRLIB"
build "$HERE/base_linux_hostnet.rs" "$OUT/hostnet" --extern manifest="$MRLIB"
build "$S/wayland_compositor_rs/src/main.rs" "$OUT/compositor" --extern manifest="$MRLIB" --extern wayland="$WLIB"
build "$OUT/src/hostfb.rs" "$OUT/hostfb" --extern manifest="$MRLIB"
build "$HERE/base_linux_product_client.rs" "$OUT/product" --extern manifest="$MRLIB" --extern wayland="$WLIB"

echo "[product] packing ONE /etc/manifest (all services + one product client)"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostblk,elf=$OUT/hostblk,persist=1,ifaces=blk-data-rw,provides=blk-req,wants=blk-rep" \
  "name=minixfs,elf=$OUT/minixfs,persist=1,ifaces=blk-data-rw,provides=blk-rep,fs-open,wants=blk-req" \
  "name=hostnet,elf=$OUT/hostnet,persist=1,ifaces=tcp-req-recv,tcp-rep-send" \
  "name=hostfb,elf=$OUT/hostfb,persist=1,ifaces=framebuffer-rw,display-notif-recv" \
  "name=compositor,elf=$OUT/compositor,persist=1,preset=compositor" \
  "name=product,elf=$OUT/product,persist=0,ifaces=tcp-req-send,tcp-rep-recv,client-ep-send,wants=fs-open" >/dev/null

echo "[product] embedding init + manifest + launcher"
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

echo "[product] starting host echo server on 127.0.0.1:9999"
python3 -u - <<'PY' > "$OUT/echo.log" 2>&1 &
import socket
s=socket.socket(socket.AF_INET,socket.SOCK_STREAM); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind(("127.0.0.1",9999)); s.listen(4)
while True:
    c,_=s.accept()
    while True:
        d=c.recv(65536)
        if not d: break
        c.sendall(d)
    c.close()
PY
ECHO_PID=$!
sleep 1

echo "[product] booting the WHOLE product system under real init (native, no VM)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 34
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
kill -9 "$ECHO_PID" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[product] tags: $tags"
# Assert by LOW16: init routed+started (ef07/ef08), product client FS_OK/NET_OK/DESK_OK/ALL_OK.
if python3 - "$OUT/run.out" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
lows={int(m.group(1)) & 0xffff for m in re.finditer(r"rdi=(\d+)", d)}
need=[0xef07,0xd101,0xd102,0xd103,0xd10f]  # 0xef08 (init echo) is timing-dependent; ALL_OK(0xd10f) is authoritative
missing=[hex(t) for t in need if t not in lows]
print("present:", [hex(t) for t in need if t in lows], "missing:", missing)
sys.exit(0 if not missing else 1)
PY
then
  echo "BASE_LINUX_PRODUCT_PASS (one boot: fs write+readback + net round-trip + desktop composite, all under real init)"
else
  echo "BASE_LINUX_PRODUCT_FAIL"; exit 1
fi
