#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_net.sh — run the REAL easyos NETSTACK over HOST TCP SOCKETS, booted by
# the REAL init from /etc/manifest, and prove a TCP client connects/sends/receives.
#
#   hostnet_rs : a netstack service that speaks the exact TCP-terminal protocol
#                (tcp_open/state/write/read/close over TCP_REQ/TCP_REP + a shared
#                dataspace) but is backed by a real Linux TCP socket. So the REAL
#                easyos client `tcpver` runs unmodified and its bytes actually leave
#                the process.
#   init       : spawns hostnet + tcpver from /etc/manifest, using its NET_REQ/NET_REP
#                endpoint pair (ifaces tcp-req-recv/tcp-rep-send for the server,
#                preset=netclient for the client).
#   host echo  : a real echo server on 127.0.0.1:9999; tcpver connects to the
#                microkernel gateway 10.0.2.2:9999, which hostnet maps to loopback.
#
# Success = BASE_LINUX_NET_PASS: tcpver opens, connects, writes 4096 bytes, reads
# them back byte-for-byte (0x710d), and exits 0.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"; M="$UL/manifest"
K="${EASY_KERNEL:-$UL/../easy-os-kernel}"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/net"
mkdir -p "$OUT/src" "$OUT/embed"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"

echo "[net] building easyrt + manifest (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"

build() { local src="$1" out="$2"; shift 2
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" "$@" -o "$out" "$src"
}

echo "[net] building real init + hostnet + real tcpver client for linux-gnu"
build "$S/init_rs/src/main.rs" "$OUT/init" --extern manifest="$MRLIB"
build "$HERE/base_linux_hostnet.rs" "$OUT/hostnet" --extern manifest="$MRLIB"
build "$S/tcpver/src/main.rs" "$OUT/tcpver" --extern manifest="$MRLIB"

echo "[net] packing /etc/manifest (hostnet + tcpver, inline ELFs)"
MK="${EASY_KERNEL:-$K}/testprog/mkmanifest.py"
[ -f "$MK" ] || MK="$(find "$K" -name mkmanifest.py 2>/dev/null | head -1)"
[ -f "$MK" ] || { echo "mkmanifest.py not found"; exit 1; }
python3 "$MK" "$OUT/manifest.bin" \
  "name=hostnet,elf=$OUT/hostnet,persist=1,ifaces=tcp-req-recv,tcp-rep-send" \
  "name=tcpver,elf=$OUT/tcpver,persist=0,preset=netclient" >/dev/null

echo "[net] embedding init + manifest + launcher"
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

echo "[net] starting host echo server on 127.0.0.1:9999"
python3 -u - <<'PY' > "$OUT/echo.log" 2>&1 &
import socket,sys
s=socket.socket(socket.AF_INET,socket.SOCK_STREAM)
s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
s.bind(("127.0.0.1",9999)); s.listen(1)
c,_=s.accept()
while True:
    d=c.recv(65536)
    if not d: break
    c.sendall(d)
c.close(); s.close()
print("echo done")
PY
ECHO_PID=$!
sleep 1

echo "[net] booting REAL init -> hostnet + tcpver (native, no VM)"
set +e
( setsid $EMU_PREFIX "$OUT/launch" > "$OUT/run.out" 2>&1 & echo $! > "$OUT/pid" )
sleep 20
kill -9 -"$(cat "$OUT/pid")" 2>/dev/null
kill -9 "$ECHO_PID" 2>/dev/null
set -e
tags=$(grep -aoE "rdi=[0-9]+" "$OUT/run.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[net] tags: $tags"
# tcpver: 0x7108 (wrote) + 0x710d (read back) + 0x71ff (done), and child exit 0.
if grep -qaE "rdi=268464392\\b" "$OUT/run.out" && \
   grep -qaE "rdi=268464397\\b" "$OUT/run.out" && \
   grep -qaE "rdi=29183\\b" "$OUT/run.out"; then
  echo "BASE_LINUX_NET_PASS (real init + hostnet over host sockets; TCP open/write/read-back OK)"
else
  cat "$OUT/run.out"; echo "BASE_LINUX_NET_FAIL"; exit 1
fi
