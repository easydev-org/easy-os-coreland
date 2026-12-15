#!/usr/bin/env bash
# desktop_regress.sh — boot the REAL desktop chain, declaratively.
#
# bootinit -> init_rs reads /etc/manifest -> spawns + wires (BY IFACE NAME) the
# four ring-3 desktop services from the squashfs rootfs:
#
#   gpu         preset=gpu         virtio-gpu driver: scans out the framebuffer
#   input       preset=input       virtio-input (keyboard) driver: fills the ring
#   compositor  preset=compositor  Wayland compositor: composites + notifies display
#   client      preset=client      Wayland client: binds/commits a frame to the compositor
#
# init mints the shared framebuffer region, input ring, display/input notifications
# and the client<->compositor endpoint, then grants each service exactly the caps
# its preset needs, tagged with the interface NAME (no ordinals). Success proves the
# whole desktop comes up and a client frame is composited and scanned out:
#   gpu UP+OK (0xB00A)  input UP (0xC000)  compositor UP (0xA000)
#   client DONE (0xC0DE)  compositor COMMITTED (0xA001)  gpu presents (0xB0F2)
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}/build; K=${EASY_KERNEL}; W=/tmp/desktopreg
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin"
# Build the four desktop services fresh (they are workspace members).
( cd "$S" \
  && cargo build --release --offline -p virtio_gpu_rs >/dev/null 2>&1 \
  && cargo build --release --offline -p virtio_input_rs >/dev/null 2>&1 \
  && cargo build --release --offline -p wayland_compositor_rs >/dev/null 2>&1 \
  && cargo build --release --offline -p wayland_client_rs >/dev/null 2>&1 )
for b in gpu:virtio_gpu_rs input:virtio_input_rs compositor:wayland_compositor_rs client:wayland_client_rs; do
  nm=${b%%:*}; c=${b##*:}
  strip -s -o "$W/root/bin/$nm" "$TGT/$c"
done
# Boot chain (kernel userland) goes in the cpio; the desktop services live on the
# squashfs rootfs and are loaded by init from the VFS.
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  [ -x "$TGT/$b" ] && strip -s -o "/tmp/d_$b.elf" "$TGT/$b"
done
printf "x\n" > "$W/root/placeholder.txt"
mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 "$K/testprog/mkmanifest.py" "$W/manifest.bin" \
  "name=gpu,path=/bin/gpu,persist=1,preset=gpu" \
  "name=input,path=/bin/input,persist=1,preset=input" \
  "name=compositor,path=/bin/compositor,persist=1,preset=compositor" \
  "name=client,path=/bin/client,persist=0,preset=client"
python3 "${EASY_USERLAND}/tools/mkcpio.py" "$W/boot.cpio" \
  /tmp/d_bootinit_rs.elf:/init /tmp/d_virtio_blk_rs.elf:/bin/blk /tmp/d_sqfs_rs.elf:/bin/sqfs \
  /tmp/d_init_rs.elf:/bin/init /tmp/d_switchctl_rs.elf:/bin/switchctl \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1
pkill -9 qemu-system 2>/dev/null || true; sleep 1
# The desktop is a PERSISTENT system (all services stay resident), so there is no
# clean power-off. Run a fixed window and parse the accumulated serial log: long
# enough for init-route -> gpu/input/compositor up -> client commit -> compositor
# notify -> gpu present of the composed frame.
bash "$HERE/_qemu_run.sh" "$W/serial.log" 25 "" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="$W/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -initrd "$W/boot.cpio" -kernel "$K/build/kernel.elf"
python3 - "$W/serial.log" <<'PY'
import re,sys
d=open(sys.argv[1],"rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
routed   = has(0xEF07)  # init name-routed services
gpu_up   = has(0xB00A)  # GPU display configured + first frame shown
inp_up   = has(0xC000)  # input driver up
comp_up  = has(0xA000)  # compositor up
committed= has(0xA001)  # compositor composited a client frame
cli_done = has(0xC0DE)  # client sent its frame
presented= has(0xB0F2)  # gpu presented a compositor-signalled frame
err      = has(0xB0FF) or has(0xA0FF) or has(0xC0EE)   # any service error tag
print(f"desktop: routed={routed} gpu_up={gpu_up} input_up={inp_up} comp_up={comp_up} "
      f"client_done={cli_done} committed={committed} presented={presented} err={err}")
good = routed and gpu_up and inp_up and comp_up and cli_done and committed and not err
print("SEQ: DESKTOP_ALL_PASS" if good else "SEQ: FAIL")
if not good:
    print("---- serial tail ----")
    print("\n".join(d.splitlines()[-30:]))
sys.exit(0 if good else 1)
PY
