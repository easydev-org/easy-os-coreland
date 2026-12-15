#!/usr/bin/env bash
# run_regress_aarch64.sh — boot the aarch64-portable microkernel regress tests under
# qemu-system-aarch64 and assert their success markers. The aarch64 analogue of
# run_regress.sh for the tests that need NO virtio-blk (no fs/net/desktop).
#
# Requires EASY_KERNEL (dir with build/kernel-aarch64.elf) and EASY_USERLAND.
# Each test's root task + children are built for aarch64-unknown-none (rust-lld,
# @0x8000000000), the children are embedded into the root's crate src as .elf, and
# the root is booted as the initrd on qemu-system-aarch64.
set -u
: "${EASY_KERNEL:?set EASY_KERNEL}"
: "${EASY_USERLAND:?set EASY_USERLAND}"
S="$EASY_USERLAND/build/deps/easy-os-servers"
R="$EASY_USERLAND/build/deps/easy-os-easyrt"
KERNEL="$EASY_KERNEL/build/kernel-aarch64.elf"
[ -f "$KERNEL" ] || { echo "missing $KERNEL"; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
FF="-C panic=abort -C opt-level=2 -C relocation-model=pic -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie -C link-arg=--image-base=0x8000000000 -C link-arg=--build-id=none"
W=/tmp/reg_a64; rm -rf "$W"; mkdir -p "$W"
cd "$S"
rustc --edition 2021 --target aarch64-unknown-none --crate-type lib --crate-name easyrt "$R/src/lib.rs" -o "$W/libeasyrt.rlib" 2>/dev/null
rustc --edition 2021 --target aarch64-unknown-none --crate-type lib --crate-name manifest "$EASY_USERLAND/manifest/src/lib.rs" -o "$W/libmanifest.rlib" 2>/dev/null
cat > "$W/base.dts" <<'DTS'
/dts-v1/;
/ {
  #address-cells = <2>; #size-cells = <2>;
  compatible = "linux,dummy-virt";
  memory@40000000 { device_type = "memory"; reg = <0x0 0x40000000 0x0 0x10000000>; };
  chosen { stdout-path = "/pl011@9000000"; };
  pl011@9000000 { compatible = "arm,pl011"; reg = <0x0 0x09000000 0x0 0x1000>; };
  gic@8000000 { compatible = "arm,gic-v2"; reg = <0x0 0x08000000 0x0 0x10000>, <0x0 0x08010000 0x0 0x10000>; };
  virtio_mmio@a000000 { compatible = "virtio,mmio"; reg = <0x0 0x0a000000 0x0 0x200>; };
};
DTS

buildp() { # out srcpath
  rustc --edition 2021 --target aarch64-unknown-none $FF -C linker=rust-lld \
    --extern easyrt="$W/libeasyrt.rlib" --extern manifest="$W/libmanifest.rlib" \
    -o "$1" "$2" 2>&1 | grep -E "^error" | head -3 || true
}

fail=0
run_test() { # name crate gitkeep... mainsrc marker [child srcpath:elfname]...
  local name="$1" crate_src="$2" mainrel="$3" marker="$4"; shift 4
  local cd="$W/$name"; mkdir -p "$cd"
  for spec in "$@"; do
    IFS=: read -r srcp elfname <<< "$spec"
    buildp "$cd/${elfname%.elf}" "$S/$srcp"
    cp "$cd/${elfname%.elf}" "$S/$crate_src/$elfname"
  done
  buildp "$cd/root" "$S/$mainrel"
  ( cd "$S" && git checkout -- "*.elf" 2>/dev/null || true )
  local sz end; sz=$(stat -c%s "$cd/root"); end=$((0x44000000+sz))
  sed "s|chosen {|chosen { linux,initrd-start = <0x44000000>; linux,initrd-end = <0x$(printf %x $end)>;|" "$W/base.dts" > "$W/t.dts"
  dtc -I dts -O dtb "$W/t.dts" -o "$W/t.dtb" 2>/dev/null
  local log="$cd/serial.log"; : > "$log"
  timeout 25 qemu-system-aarch64 -machine virt,secure=on -cpu cortex-a57 -m 256M -nographic -no-reboot -nic none \
    -device loader,file="$W/t.dtb",addr=0x48000000,force-raw=on \
    -device loader,file="$cd/root",addr=0x44000000,force-raw=on \
    -kernel "$KERNEL" > "$log" 2>&1 || true
  if grep -qaE "$marker" "$log"; then echo "$name :: PASS"; else echo "$name :: FAIL (want $marker)"; fail=1; fi
}

run_test idl        idlver/src     idlver/src/main.rs   "rdi=25408" \
  "calcserver_rs/src/main.rs:calcserver.elf" "calcclient_rs/src/main.rs:calcclient.elf"
run_test session    sessionver/src sessionver/src/main.rs "rdi=25408" \
  "sessionver/src/srv.rs:srv.elf" "sessionver/src/cli.rs:cli.elf"
run_test name       namever/src    namever/src/main.rs  "rdi=25408" \
  "namever/src/ns.rs:ns.elf" "namever/src/p.rs:prov.elf" "namever/src/r.rs:res.elf"
run_test live       livever/src    livever/src/main.rs  "rdi=25488" \
  "livever/src/srv.rs:srv.elf" "livever/src/clia.rs:clia.elf" "livever/src/clib.rs:clib.elf"
run_test reap       reapver/src    reapver/src/main.rs  "rdi=29097" \
  "reapver/src/srv.rs:srv.elf" "reapver/src/cli.rs:cli.elf"
run_test resilience resolverver/src resolverver/src/main.rs "rdi=29072" \
  "resolverver/src/srv1.rs:srv1.elf" "resolverver/src/srv2.rs:srv2.elf" "resolverver/src/cli.rs:cli.elf"

[ "$fail" -eq 0 ] && echo "AARCH64_REGRESS_PASS" || { echo "AARCH64_REGRESS_FAIL"; exit 1; }
