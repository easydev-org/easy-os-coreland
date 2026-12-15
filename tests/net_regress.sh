#!/usr/bin/env bash
# net_regress.sh — TCP-terminal regression. Boots netstack (role NET) + tcpver
# (role NETCLIENT). tcpver connects outbound to a host *echo* server on
# 10.0.2.2:9999, writes a 4096-byte pattern through a shared dataspace (WRITE),
# then reads the echo back into the dataspace (READ) and verifies it. This
# exercises the full Genode-style TCP terminal: only lengths cross the IPC
# boundary; bulk bytes travel through the shared region.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S=${EASY_USERLAND}/build/deps/easy-os-servers
U=${EASY_USERLAND}/build
K=${EASY_KERNEL}
rm -rf /tmp/netreg; mkdir -p /tmp/netreg/root/bin
strip -s -o /tmp/netreg/root/bin/netstack "$S/target/x86_64-unknown-none/release/netstack_rs"
strip -s -o /tmp/netreg/root/bin/tcpver   "$S/target/x86_64-unknown-none/release/tcpver"
mksquashfs /tmp/netreg/root /tmp/netreg/disk.img -noappend -comp gzip -b 4096 >/dev/null 2>&1
python3 ${EASY_KERNEL}/testprog/mkmanifest.py /tmp/netreg/manifest.bin \
  "name=net,path=/bin/netstack,need=0,persist=1,preset=net" \
  "name=tcpver,path=/bin/tcpver,need=0,persist=0,preset=netclient" >/dev/null 2>&1
for s in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do strip -s -o "/tmp/f_$s.elf" "$U/$s.elf"; done
python3 ${EASY_USERLAND}/tools/mkcpio.py /tmp/netreg/boot.cpio \
  /tmp/f_bootinit_rs.elf:/init /tmp/f_virtio_blk_rs.elf:/bin/blk /tmp/f_sqfs_rs.elf:/bin/sqfs \
  /tmp/f_init_rs.elf:/bin/init /tmp/f_switchctl_rs.elf:/bin/switchctl /tmp/netreg/manifest.bin:/etc/manifest \
  DIR:/bin DIR:/etc >/dev/null 2>&1
# Host echo server on 127.0.0.1:9999; slirp routes guest 10.0.2.2 -> host loopback.
cat > /tmp/netreg/host.py <<'PY'
import socket
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 9999)); srv.listen(1); srv.settimeout(40)
try:
    c,_ = srv.accept(); c.settimeout(20)
    data=b""
    while len(data)<4096:
        d=c.recv(4096-len(data))
        if not d: break
        data+=d
    exp=bytes((i*7+11)&0xff for i in range(4096))
    fnv=1469598103934665603
    for b in data: fnv=((fnv^b)*1099511628211)&0xffffffffffffffff
    print("NETREGRESS got=%d match=%s fnv=%#x" % (len(data), data==exp, fnv&0xffffffff))
    # Echo the (verified) bytes straight back for the guest READ path.
    c.sendall(data)
    c.close()
except Exception as ex:
    print("NETREGRESS server error:", ex)
PY
python3 /tmp/netreg/host.py > /tmp/netreg/host.log 2>&1 &
HP=$!
pkill -9 qemu-system 2>/dev/null || true; sleep 1
bash "$HERE/_qemu_run.sh" /tmp/netreg/serial.log 45 "rdi=29183" -- \
 -machine microvm,accel=kvm -cpu "${EASY_QEMU_CPU:-host,+vmx}" -smp 2 -m 1024M \
  -nographic -no-reboot -global virtio-mmio.force-legacy=false \
  -drive id=hd0,file="/tmp/netreg/disk.img",readonly=on,if=none,format=raw -device virtio-blk-device,drive=hd0 \
  -device virtio-gpu-device -device virtio-keyboard-device \
  -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
  -initrd /tmp/netreg/boot.cpio -kernel "$K/build/kernel.elf"
wait $HP 2>/dev/null || true
cat /tmp/netreg/host.log
python3 - <<'PY'
import re
d=open("/tmp/netreg/serial.log","rb").read().decode("latin1")
vals=[int(m.group(1)) for m in re.finditer(r"rdi=(\d+)",d)]
def has(t): return any((v&0xffff)==t for v in vals)
def g(t): return [(v>>16)&0xffff for v in vals if (v&0xffff)==t]
print("guest: up=%s open_ok=%s connected=%s write=%s read_back=%s done=%s #PF=%s" % (
  has(0x7101), g(0x7104), has(0x7106), g(0x7108), g(0x710D), has(0x71FF), "#PF" in d))
ok = has(0x7101) and (g(0x7104)==[1]) and has(0x7106) and (g(0x7108)==[4096]) and (g(0x710D)==[4096]) and has(0x71FF) and ("#PF" not in d)
print("RESULT:", "PASS" if ok else "FAIL")
PY
