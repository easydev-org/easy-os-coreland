#!/usr/bin/env bash
# issue46_smoke.sh — issue #46 regression: non-PIE ET_EXEC at 0x401000.
#
# Before the high-half kernel (seL4-style direct map at PBASE, kernel image at
# KBASE, user VSpace low half private) the kernel identity-mapped RAM at low
# VAs (PML4[0]) and copied PML4[0] into every user VSpace, so a user page below
# ram_top (~3 GiB) could not be mapped: Page_Map failed with FailedLookup
# (huge-leaf PDPT/PD entries) and the ring-3 fallback with DeleteFirst.
#
# This test boots linuxserver with a static non-PIE ET_EXEC linked at
# 0x401000 (text) / 0x403000 (data) and asserts it runs and can write its
# low-address .data:
#   ETEXEC_HELLO_OK  (entry at 0x401000 executed)
#   ETEXEC_DATA_OK   (writable mapping below 3 GiB)
set -euo pipefail
export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
HERE="$(cd "$(dirname "$0")" && pwd)"
C="$(cd "$HERE/.." && pwd)"
K="${EASY_KERNEL:-$(cd "$C/../easy-os-kernel" && pwd)}"
UX="${EASY_UNIXULATOR:-$(cd "$C/../tmp/unixulator" && pwd)}"
OUT="${ISSUE46_OUT:-$HOME/tmp/issue46-smoke}"
TGT=x86_64-unknown-none
rm -rf "$OUT"; mkdir -p "$OUT/elfs"
echo "[1] kernel"
( cd "$K" && bash build.sh >/dev/null 2>&1 )
echo "[2] coreland services"
( cd "$C" && cargo build --release --offline --target "$TGT" -p init -p platformd -p stored -p consoled -p timerd -p named -p virtio-netd -p netd -p virtio-gpud -p virtio-inputd -p displayd -p imagefsd -p vfsd -p memd >/dev/null 2>&1 )
echo "[3] linuxserver"
( cd "$UX" && cargo build --release --offline 2>&1 | grep -E '^error' -A5 | head -5 || true )
for b in init platformd stored consoled timerd named virtio-netd netd virtio-gpud virtio-inputd displayd imagefsd vfsd memd; do
  cp "$C/target/$TGT/release/$b" "$OUT/elfs/$b"
done
cp "$UX/target/$TGT/release/linuxserver" "$OUT/elfs/linuxserver"
echo "[4] non-PIE ET_EXEC at 0x401000"
cat > "$OUT/hello.S" <<'ASM'
.section .text
.global _start
_start:
    mov $1, %rax        /* write(1, msg, len) */
    mov $1, %rdi
    lea msg(%rip), %rsi
    mov $msglen, %rdx
    syscall
    lea counter(%rip), %rax
    movl $0x12345678, (%rax)
    movl (%rax), %ebx
    cmp $0x12345678, %ebx
    jne bad
    mov $1, %rax
    mov $1, %rdi
    lea okmsg(%rip), %rsi
    mov $oklen, %rdx
    syscall
    mov $60, %rax
    xor %rdi, %rdi
    syscall
bad:
    mov $60, %rax
    mov $1, %rdi
    syscall
.section .rodata
msg: .ascii "ETEXEC_HELLO_OK\n"
.set msglen, . - msg
okmsg: .ascii "ETEXEC_DATA_OK\n"
.set oklen, . - okmsg
.section .data
.align 4
counter: .long 0
ASM
as --64 -o "$OUT/hello.o" "$OUT/hello.S"
ld -Ttext=0x401000 -Tdata=0x403000 --oformat=elf64-x86-64 -o "$OUT/elfs/hello" "$OUT/hello.o"
readelf -h "$OUT/elfs/hello" | grep -q 'Type:.*EXEC' || { echo "hello is not ET_EXEC"; exit 1; }
readelf -h "$OUT/elfs/hello" | grep -q 'Entry point address:.*401000' || { echo "hello entry not 0x401000"; exit 1; }
echo "[5] rootfs + manifest"
( cd "$C" && cargo build --offline --manifest-path easy-manifests/Cargo.toml --target x86_64-unknown-linux-gnu >/dev/null 2>&1 )
EM="$C/easy-manifests/target/x86_64-unknown-linux-gnu/debug/easy-manifests"
python3 - "$OUT/rootfs.img" "$OUT/elfs/hello" <<'PY'
import struct, sys
data = open(sys.argv[2], 'rb').read()
ents = [(b"/", 1, 0o040755, b""), (b"/bin", 1, 0o040755, b""),
        (b"/hello", 0, 0o100755, data),
        (b"/etc", 1, 0o040755, b""), (b"/etc/cube", 1, 0o040755, b""),
        (b"/etc/cube/cmd", 0, 0o100644, b"/hello\x00")]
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
PY
cat > "$OUT/qemu_issue46.ncl" <<NCL
# coreland base + linuxserver running a non-PIE ET_EXEC at 0x401000 (issue #46).
let platformd = import "$C/platformd/service.ncl" in
let stored = import "$C/stored/service.ncl" in
let consoled = import "$C/consoled/service.ncl" in
let timerd = import "$C/timerd/service.ncl" in
let named = import "$C/named/service.ncl" in
let virtio-netd = import "$C/virtio-netd/service.ncl" in
let netd = import "$C/netd/service.ncl" in
let virtio-gpud = import "$C/virtio-gpud/service.ncl" in
let virtio-inputd = import "$C/virtio-inputd/service.ncl" in
let displayd = import "$C/displayd/service.ncl" in
let imagefsd = import "$C/imagefsd/service.ncl" in
let vfsd = import "$C/vfsd/service.ncl" in
let memd = import "$C/memd/service.ncl" in
let linuxserver = import "$UX/service.ncl" in
{
  generation = 1,
  services = [
    platformd.apply {},
    stored.apply {},
    consoled.apply {},
    timerd.apply {},
    named.apply {},
    virtio-netd.apply {},
    netd.apply { deps = ["virtio-netd"] },
    virtio-gpud.apply {},
    virtio-inputd.apply {},
    displayd.apply { options = { width = 1024, height = 768, bpp = 32 }, deps = ["virtio-gpud"] },
    imagefsd.apply { deps = ["stored"] },
    vfsd.apply { deps = ["imagefsd"] },
    memd.apply { options = { pool_bits = 27 } },
    linuxserver.apply { deps = ["vfsd", "displayd", "virtio-inputd", "netd", "memd"] },
  ],
}
NCL
"$EM" "$OUT/manifest.bin" --nickel "$OUT/qemu_issue46.ncl" --check "$OUT/elfs" 2>&1 | tail -1
"$EM" "$OUT/manifest.bin" --nickel "$OUT/qemu_issue46.ncl" --disk "$OUT/disk.img" --disk-blocks 262144 \
  --rootfs "$OUT/rootfs.img" --rootfs-service imagefsd "$OUT/elfs" >/dev/null 2>&1
python3 - "$OUT/elfs/init" <<'PYPAD'
import sys
p = sys.argv[1]
d = open(p, "rb").read()
pad = (-len(d)) % 4096
if pad: open(p, "wb").write(d + b"\0" * pad)
PYPAD
cp "$K/build/kernel.elf" "$OUT/kernel.elf"
echo "[6] run"
( cd "$OUT" && timeout 50 qemu-system-x86_64 \
  -machine microvm,pcie=on,accel=kvm -cpu host -smp 1 -m 3G -nographic -no-reboot \
  -global virtio-mmio.force-legacy=false \
  -device virtio-gpu-device,xres=1024,yres=768 \
  -device virtio-keyboard-device -device virtio-mouse-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -drive id=hd0,file=disk.img,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -initrd elfs/init -kernel kernel.elf > serial.log 2>&1 || true )
tr -d '\r' < "$OUT/serial.log" | grep -a -E 'ETEXEC|\[lsrv\]|hello|FAIL|panic|fault' | tail -16
if grep -aq 'ETEXEC_HELLO_OK' "$OUT/serial.log" && grep -aq 'ETEXEC_DATA_OK' "$OUT/serial.log" \
   && ! grep -aq 'ETEXEC_FAIL' "$OUT/serial.log"; then
  echo "ISSUE46_SMOKE_PASS"
else
  echo "ISSUE46_SMOKE_FAIL"; exit 1
fi
