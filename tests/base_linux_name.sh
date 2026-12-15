#!/usr/bin/env bash
TGT="${EASY_LINUX_TARGET:-x86_64-unknown-linux-gnu}"
case "$TGT" in *aarch64*) TGT_LINKER=aarch64-linux-gnu-gcc;; *riscv64*) TGT_LINKER=riscv64-linux-gnu-gcc;; *) TGT_LINKER=cc;; esac
HOST_ARCH=$(uname -m)
EMU_PREFIX=""
case "$TGT" in
  *aarch64*) [ "$HOST_ARCH" = aarch64 ] || EMU_PREFIX="qemu-aarch64 -s 67108864 -L /usr/aarch64-linux-gnu";;
  *riscv64*) [ "$HOST_ARCH" = riscv64 ] || EMU_PREFIX="qemu-riscv64 -s 67108864 -L /usr/riscv64-linux-gnu";;
esac
# base_linux_name.sh — the REAL named-service registry (namever) running under the
# base-linux backend. This is the base-linux counterpart of name_regress (x86
# microkernel): a nameserver + provider that publishes "echo" + resolver that looks
# "echo" up BY NAME (never learns the endpoint id), gets a capability, and calls it.
#
# Same verifier sources as the microkernel test (namever/src/*.rs); easyrt's
# base-linux backend provides endpoint/cap/SCM_RIGHTS semantics on Linux primitives.
# Success = RESOLVER_OK (0x6376) + NAME_OK (0x6340).
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$(cd "$HERE/.." && pwd)"
if [ -n "${EASY_USERLAND:-}" ]; then UL="$(cd "$EASY_USERLAND" && pwd)"; else UL="$(cd "$S/../../.." && pwd)"; fi
RT="$UL/build/deps/easy-os-easyrt"
M="$UL/manifest"
OUT="${EASY_BASELINUX_OUT:-$RT/target/base-linux}/name"
mkdir -p "$OUT"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.cargo/bin:$PATH"
[ -d "$RT" ] || { echo "need easyrt at $RT"; exit 1; }
[ -d "$M" ]  || { echo "need manifest at $M"; exit 1; }

echo "[name] building easyrt (linux-gnu)"
( cd "$RT" && RUSTFLAGS="-C panic=abort -C opt-level=2" \
    cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
LIB="$RT/target/$TGT/debug/libeasyrt.rlib"

echo "[name] building manifest (linux-gnu, isolated)"
MB="$OUT/manifest-build"; rm -rf "$MB"; mkdir -p "$MB"
cp -f "$M/Cargo.toml" "$MB/Cargo.toml"; cp -rf "$M/src" "$MB/src"
if ! grep -q "^\[workspace\]" "$MB/Cargo.toml"; then printf "\n[workspace]\n" >> "$MB/Cargo.toml"; fi
( cd "$MB" && cargo build --target $TGT 2>&1 | grep -iE "^error|error\[" && exit 1 || true )
MRLIB="$MB/target/$TGT/debug/libmanifest.rlib"
[ -f "$MRLIB" ] || { echo "manifest rlib missing"; exit 1; }

build() { local src="$1" out="$2"
  rustc --edition 2021 --target $TGT -C linker=$TGT_LINKER -O \
    -C panic=abort -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    --extern easyrt="$LIB" --extern manifest="$MRLIB" -o "$out" "$src"
}

echo "[name] building the REAL nameserver + provider + resolver (linux-gnu)"
build "$S/namever/src/ns.rs" "$OUT/nameserver"
build "$S/namever/src/p.rs"  "$OUT/namever_p"
build "$S/namever/src/r.rs"  "$OUT/namever_r"

# The root task embeds its children via include_bytes!("{ns,prov,res}.elf").
echo "[name] embedding children into namever root"
cp -f "$OUT/nameserver" "$S/namever/src/ns.elf"
cp -f "$OUT/namever_p"  "$S/namever/src/prov.elf"
cp -f "$OUT/namever_r"  "$S/namever/src/res.elf"
build "$S/namever/src/main.rs" "$OUT/namever"
# restore the tree (the *.elf are build products)
( cd "$S" && git checkout -- namever/src/ns.elf namever/src/prov.elf namever/src/res.elf 2>/dev/null || true )

echo "[name] running (real nameserver + provider + resolver, name-based discovery)"
set +e
timeout 30 $EMU_PREFIX "$OUT/namever" >"$OUT/name.out" 2>&1
rc=$?
set -e
tags=$(grep -oE "rdi=[0-9]+" "$OUT/name.out" | sed 's/rdi=//' | while read n; do printf "0x%x\n" $((n & 0xffff)); done | sort -u | tr '\n' ' ')
echo "[name] tags: $tags"
# resolver resolved+called BY NAME (6376), root reports NAME_OK (6340).
if grep -qaE "rdi=25462\b" "$OUT/name.out" && grep -qaE "rdi=25408\b" "$OUT/name.out"; then
  cat "$OUT/name.out"
  echo "BASE_LINUX_NAME_PASS (name-based discovery: resolver got echo cap by name, call=42)"
else
  echo "rc=$rc"; cat "$OUT/name.out"; echo "BASE_LINUX_NAME_FAIL"; exit 1
fi
