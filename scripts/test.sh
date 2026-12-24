#!/usr/bin/env bash
# Host test suite for the core servers.
#
# - pure-Rust unit tests (easy-svc, console, timer, nameserver, fs-image,
#   vfsd, fs-minix) run with `cargo test --lib`;
# - fs-sqfs and the optional cross-check in fs-minix use real images built by
#   `mkfs.minix` / `mksquashfs` when those tools are installed (skipped
#   otherwise) in /tmp/mtest;
# - every workspace crate is also checked for the three bare-metal targets.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
cd "$(dirname "$0")/.."
FIX=/tmp/mtest
mkdir -p "$FIX"
if command -v mkfs.minix >/dev/null 2>&1; then
  if [ ! -s "$FIX/m256.img" ]; then
    dd if=/dev/zero of="$FIX/m256.img" bs=1024 count=256 status=none
    mkfs.minix -1 "$FIX/m256.img" 256 >/dev/null
  fi
fi
if command -v mksquashfs >/dev/null 2>&1; then
  if [ ! -s "$FIX/test.sqfs" ]; then
    rm -rf "$FIX/root"
    mkdir -p "$FIX/root/sub"
    printf 'hello world' > "$FIX/root/hello.txt"
    printf 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA' > "$FIX/root/sub/a.txt"
    ln -s hello.txt "$FIX/root/link"
    mksquashfs "$FIX/root" "$FIX/test.sqfs" -comp gzip -b 4096 -no-xattrs -noappend >/dev/null 2>&1
  fi
fi
cargo test -p easy-svc -p console -p timer -p nameserver -p fs-image \
  -p fs-minix -p fs-sqfs -p vfsd -p displayd -p store --lib --target x86_64-unknown-linux-gnu
for t in x86_64-unknown-none aarch64-unknown-none riscv64gc-unknown-none-elf; do
  cargo build --workspace --target "$t" >/dev/null
  echo "build ok: $t"
done
# Host manifest tool: verify it builds and emits a declared manifest.
cargo build --manifest-path easy-manifests/Cargo.toml --target x86_64-unknown-linux-gnu >/dev/null 2>&1
# Auto-discovery: pass ELF binaries built for the current target (if any).
ELFDIR="$FIX/elfs"; rm -rf "$ELFDIR"; mkdir -p "$ELFDIR"
for b in store console timer nameserver displayd virtio-gpu virtio-net netstack; do
  if cargo build --release -p "$b" --target x86_64-unknown-none >/dev/null 2>&1; then
    cp "target/x86_64-unknown-none/release/$b" "$ELFDIR/$b"
  fi
done
./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests "$FIX/services.bin" "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /' 
# Nickel: evaluate the example system config (imports service.ncl per repo),
# validate declarations against ELF metadata, and emit a manifest.
./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests "$FIX/nickel-sys.bin" \
  --nickel examples/system.ncl --check "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /'
./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests "$FIX/nickel-sys.bin" \
  --nickel examples/system.ncl "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /'
strings "$FIX/nickel-sys.bin" > "$FIX/nickel-sys.strings"
grep -q 'DISPLAY_GEO=128:96:32' "$FIX/nickel-sys.strings"
# Persistent store disk: three-region disk image with generation 1 active and
# generation 2 staged in the inactive A/B slot. The disk is the only boot
# medium for the manifest and service ELF images (no boot payload).
if [ -x "$ELFDIR/store" ]; then
  ./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests \
    "$FIX/gen1.bin" --nickel examples/system.ncl \
    --disk "$FIX/disk.img" --switch \
    --next-nickel examples/system-gen2.ncl "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /'
  test -s "$FIX/disk.img"
fi
echo "SERVERS_TESTS_PASS"
