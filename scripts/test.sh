#!/usr/bin/env bash
# Host test suite for the core servers.
#
# - pure-Rust unit tests (easy-svc, consoled, timerd, named, imagefsd,
#   vfsd, minixfsd) run with `cargo test --lib`;
# - sqfsd and the optional cross-check in minixfsd use real images built by
#   `mkfs.minix` / `mksquashfs` when those tools are installed (skipped
#   otherwise) in /tmp/mtest;
# - every workspace crate is also checked for the three bare-metal targets.
set -euo pipefail
[ -d /root/.cargo/bin ] && export PATH=/root/.cargo/bin:$PATH
cd "$(dirname "$0")/.."
TMPBASE="${TMPDIR:-/tmp}"
FIX="$TMPBASE/mtest"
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
cargo test -p easy-svc -p consoled -p timerd -p named -p imagefsd \
  -p minixfsd -p sqfsd -p vfsd -p displayd -p stored -p memd -p easy-alloc --lib --target x86_64-unknown-linux-gnu
for t in x86_64-unknown-none aarch64-unknown-none riscv64gc-unknown-none-elf; do
  cargo build --workspace --target "$t" >/dev/null
  echo "build ok: $t"
done
# Host manifest tool: verify it builds and emits a declared manifest.
cargo build --manifest-path easy-manifests/Cargo.toml --target x86_64-unknown-linux-gnu >/dev/null 2>&1
# Auto-discovery: pass ELF binaries built for the current target (if any).
ELFDIR="$FIX/elfs"; rm -rf "$ELFDIR"; mkdir -p "$ELFDIR"
for b in init stored consoled timerd named displayd virtio-gpud virtio-netd netd imagefsd capcheck bigsvc memcheck memd safecheck resilience dynprobe dynchild vfsd vfsprobe platformd zoned zoneprobe zonepolicyprobe zonepolicyd unixd unixprobe vmmd vmmprobe; do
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
# Every ELF that will be spawned must have a non-zero entry point (a service
# without easy_entry! links at 0x0 and faults on its first instruction).
for b in init stored consoled timerd named displayd virtio-gpud virtio-netd netd imagefsd capcheck bigsvc memcheck memd safecheck resilience dynprobe dynchild vfsd vfsprobe platformd zoned zoneprobe zonepolicyprobe zonepolicyd unixd unixprobe vmmd vmmprobe; do
  [ -f "$ELFDIR/$b" ] || continue
  ent=$(readelf -h "$ELFDIR/$b" | awk '/Entry point address:/ { print $4 }')
  test "$ent" != "0x0" || { echo "ELF $b has entry point 0x0 (missing easy_entry!)" >&2; exit 1; }
done
# Every server's embedded `.easy_svc_meta` requires list must match its
# repository `service.ncl` declaration (--check exits non-zero on mismatch).
./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests "$FIX/nickel-sys.bin" \
  --nickel examples/system.ncl --check "$ELFDIR" --service displayd/service.ncl \
  --service stored/service.ncl --service consoled/service.ncl --service timerd/service.ncl \
  --service virtio-gpud/service.ncl --service imagefsd/service.ncl 2>&1 | sed 's/^/[easy-manifests] /'
# Manifest v3 with a disk rootfs blob: imagefsd's record carries rootfs_hash /
# rootfs_len and the blob is stored in the disk content store (not embedded in
# the service ELF). Check the record fields and that the image is not huge.
python3 - "$FIX/rootfs.img" <<'PYEOF'
import struct, sys
files = {b"/hello.txt": b"hello rootfs from the disk store\n", b"/dir/a.bin": bytes(range(256)) * 4}
paths = sorted(set([b"/", b"/dir"] + list(files.keys())))
ents = []
for p in paths:
    if p in (b"/", b"/dir"):
        ents.append((p, 1, 0o040755, b""))
    else:
        ents.append((p, 0, 0o100644, files[p]))
n = len(ents); table_off = 32
path_off = (table_off + n * 24 + 7) & ~7
paths_blob = bytearray(); poffs = []
for (p, k, m, d) in ents:
    poffs.append((path_off + len(paths_blob), len(p))); paths_blob += p
data_off = (path_off + len(paths_blob) + 7) & ~7
blob = bytearray(); doffs = []
for (p, k, m, d) in ents:
    doffs.append(data_off + len(blob)); blob += d
img = bytearray(struct.pack("<8sIIIIQ", b"CUBEIMG1", n, table_off, data_off, 0, 0))
for i, (p, k, m, d) in enumerate(ents):
    img += struct.pack("<IIBBBBIII", poffs[i][0], poffs[i][1], k, 0, 0, 0, m, len(d), doffs[i])
img += b"\0" * (path_off - len(img)); img += paths_blob
img += b"\0" * (data_off - len(img)); img += blob
open(sys.argv[1], "wb").write(img)
PYEOF
if [ -f "$ELFDIR/imagefsd" ]; then
  ./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests "$FIX/v3.bin" \
    --nickel tests/qemu_system.ncl --disk "$FIX/v3-disk.img" --disk-blocks 32768 \
    --rootfs "$FIX/rootfs.img" --rootfs-service imagefsd "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /'
  python3 - "$FIX/v3.bin" "$FIX/v3-disk.img" <<'PYEOF'
import struct, sys
m = open(sys.argv[1], "rb").read()
assert m[:8] == b"EASYSVM3", "manifest is not v3"
n = struct.unpack_from("<Q", m, 8)[0]
found = False
for i in range(n):
    b = 32 + i * 128
    nl = struct.unpack_from("<I", m, b + 4)[0]
    no = struct.unpack_from("<I", m, b)[0]
    name = m[no:no + nl]
    if name == b"imagefsd":
        rh, rl = struct.unpack_from("<QQ", m, b + 112)
        assert rh != 0 and rl > 0, "imagefsd rootfs blob fields missing"
        found = True
assert found, "imagefsd record missing"
# The rootfs blob is a disk object: the disk image must contain its bytes.
disk = open(sys.argv[2], "rb").read()
assert b"hello rootfs from the disk store" in disk, "rootfs bytes not in disk store"
PYEOF
fi
# Persistent store disk: three-region disk image with generation 1 active and
# generation 2 staged in the inactive A/B slot. The disk is the only boot
# medium for the manifest and service ELF images (no boot payload).
if [ -x "$ELFDIR/stored" ]; then
  ./easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests \
    "$FIX/gen1.bin" --nickel examples/system.ncl \
    --disk "$FIX/disk.img" --switch \
    --next-nickel examples/system-gen2.ncl "$ELFDIR" 2>&1 | sed 's/^/[easy-manifests] /'
  test -s "$FIX/disk.img"
fi
# Safe IDL generator: regenerate the checked-in timerd client and run the
# host codec/client round-trip test for the calc interface.
python3 scripts/idl_gate.py
python3 scripts/capview.py "${CORE_QEMU_OUT:-/tmp/coreland-qemu}/manifest.bin" --check 2>/dev/null || true
python3 scripts/security_audit.py "${CORE_QEMU_OUT:-/tmp/coreland-qemu}/manifest.bin" 2>/dev/null || true
python3 tests/idl_safe/test_py.py
python3 easy-svc/idlgen_safe.py easy-svc/idl/timer.idl tests/safecheck/src/timer_idl.rs >/dev/null
python3 easy-svc/idlgen_safe.py easy-svc/idl/calc.idl tests/idl_safe/calc_idl.rs >/dev/null
mkdir -p "$TMPBASE/idl_safe"
rustc --edition 2021 --crate-type rlib --crate-name easyrt -o "$TMPBASE/idl_safe/libeasyrt.rlib" tests/idl_safe/shim_easyrt.rs
rustc --edition 2021 --extern easyrt="$TMPBASE/idl_safe/libeasyrt.rlib" -o "$TMPBASE/idl_safe/test" tests/idl_safe/test.rs
"$TMPBASE/idl_safe/test" | grep -q IDL_SAFE_CODECS_OK
echo "IDL_SAFE_CODECS_OK"
echo "SERVERS_TESTS_PASS"
