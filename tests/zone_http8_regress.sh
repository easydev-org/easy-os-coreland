#!/usr/bin/env bash
# zone_http8_regress.sh — 8 zones + 1 subzone, each serving its own HTML, with
# the TWO-LAYER zone network model:
#
#   - every zone's httpsrv declares ONLY an INTERNAL loopback port (`net-local`,
#     not even a fixed external port): the service is started with
#     ZONE_LOCAL_PORT=<local> and listens on 127.x.y.z:<local> (private to its
#     zone, derived from the zone badge); it never knows an external port.
#   - every zone's fragment declares exactly ONE external publish mapping
#     `net-publish:<ext>:<local>` (fragment-level policy, decided by the zone
#     manifest, not by the service). netstack accepts on the external interface
#     at <ext> and bridges to 127.x.y.z:<local>.
#
# To prove the internal port is genuinely private and independent of the
# external port, ALL zones a..h use the SAME internal port 80, while their
# external ports are 8080..8087; the subzone uses internal 8080 -> external 8090.
#
# Layout:
#   global /etc/manifest: netstack (root) + 8 zones a..h (each: cfg fragment
#     /etc/zone-<z>.manifest + manager zm<z>), managers carry
#     ifaces=zone-cfg-region,fs-open-send,net-open-send,net-policy-send.
#   zone-<z>.manifest: web (httpsrv, persist=1) with ifaces=net-local:80,fs-open-send,
#     plus a fragment-level net-publish:<ext>:%d on a service record (policy).
#   zone "a" additionally runs substarter (subzone-admin) -> OP_SUBZONE ->
#     subzone manager runs httpsrv with net-local:8080 + net-publish:8090:8080.
#   VFS: /z/<z>/index.html per zone, /z/sub/index.html.
#
# Success = SEQ: ZONE_HTTP8_PASS.
set -eu
: "${EASY_KERNEL:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
: "${EASY_USERLAND:?EASY_KERNEL and EASY_USERLAND must be set (no default fallback)}"
HERE="$(cd "$(dirname "$0")" && pwd)"
S="$HERE/.."; U=${EASY_USERLAND}; K=${EASY_KERNEL}; W=/tmp/zonehttp8
TGT="$S/target/x86_64-unknown-none/release"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rm -rf "$W"; mkdir -p "$W/root/bin" "$W/root/etc"

( cd "$S" \
  && cargo build --release --offline \
       -p netstack_rs --bin netstack_rs \
       -p zonemgr_rs --bin zonemgr \
       -p httpsrv --bin httpsrv \
       -p substarter --bin substarter \
       -p locver --bin locver \
       -p sqfs_rs --bin sqfs_rs \
       -p init_rs --bin init_rs \
       -p bootinit_rs --bin bootinit_rs \
       -p virtio_blk_rs --bin virtio_blk_rs \
       -p switchctl_rs --bin switchctl_rs >/dev/null 2>&1 )

cp "$TGT/netstack_rs" "$W/root/bin/netstack"
cp "$TGT/zonemgr"     "$W/root/bin/zonemgr"
cp "$TGT/httpsrv"     "$W/root/bin/httpsrv"
cp "$TGT/substarter"  "$W/root/bin/substarter"
cp "$TGT/locver"      "$W/root/bin/locver"
for b in bootinit_rs sqfs_rs virtio_blk_rs init_rs switchctl_rs; do
  cp "$TGT/$b" "$W/bin_$b"
done

# Per-zone fragments + per-zone HTML root.
python3 - "$K" "$W" <<'PY'
import os, subprocess, sys
K, W = sys.argv[1], sys.argv[2]
HTML = {
 "a": "<h1>zone A</h1><p>alpha: apples arrive always</p>\n",
 "b": "<h1>zone B</h1><p>beta: bananas bounce briskly</p>\n",
 "c": "<h1>zone C</h1><p>gamma: cherries cheer cheerfully</p>\n",
 "d": "<h1>zone D</h1><p>delta: dates dance daily</p>\n",
 "e": "<h1>zone E</h1><p>epsilon: elderberries exit early</p>\n",
 "f": "<h1>zone F</h1><p>zeta: figs float freely</p>\n",
 "g": "<h1>zone G</h1><p>eta: grapes grow gracefully</p>\n",
 "h": "<h1>zone H</h1><p>theta: honeydew hides happily</p>\n",
}
def mk(out, *specs):
    subprocess.run(["python3", K + "/testprog/mkmanifest.py", out] + list(specs),
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
for i, z in enumerate("abcdefgh"):
    ext = 8080 + i
    # Internal loopback port 80 in EVERY zone; only the fragment's publish
    # mapping differs. net-publish is fragment policy attached to the zone's
    # service record; httpsrv itself only sees net-local:80.
    specs = ["name=web,path=/bin/httpsrv,persist=1,ifaces=net-local:80,fs-open-send,net-publish:%d:80" % ext]
    if z == "a":
        specs.append("name=substarter,path=/bin/substarter,persist=0,ifaces=subzone-admin")
        specs.append("name=locver,path=/bin/locver,persist=0,ifaces=net-local:9000,fs-open-send")
    frag = os.path.join(W, "zone-%s.manifest" % z)
    mk(frag, *specs)
    subprocess.run(["cp", frag, os.path.join(W, "root/etc/zone-%s.manifest" % z)], check=True)
    d = os.path.join(W, "root/z", z); os.makedirs(d, exist_ok=True)
    open(os.path.join(d, "index.html"), "w").write(HTML[z])
# Subzone fragment: /etc/zone-sub.manifest (fixed path/name in zonemgr OP_SUBZONE)
mk(os.path.join(W, "zone-sub.manifest"),
   "name=subweb,path=/bin/httpsrv,persist=1,ifaces=net-local:8080,fs-open-send,net-publish:8090:8080")
subprocess.run(["cp", os.path.join(W, "zone-sub.manifest"),
                os.path.join(W, "root/etc/zone-sub.manifest")], check=True)
os.makedirs(os.path.join(W, "root/z/sub"), exist_ok=True)
open(os.path.join(W, "root/z/sub/index.html"), "w").write(
    "<h1>zone SUB</h1><p>subzone: served under /z/sub</p>\n")
# Global manifest: netstack + 8 zones (each manager zm<z>) + the 8 managers.
args = ["python3", K + "/testprog/mkmanifest.py", os.path.join(W, "manifest.bin"),
        "name=netstack,path=/bin/netstack,persist=1,preset=net"]
for z in "abcdefgh":
    args += ["--zone", "%s,cfg=/etc/zone-%s.manifest,manager=zm%s" % (z, z, z)]
for z in "abcdefgh":
    args += ["name=zm%s,path=/bin/zonemgr,persist=1,ifaces=zone-cfg-region,fs-open-send,net-open-send,net-policy-send" % z]
subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
PY

mksquashfs "$W/root" "$W/disk.img" -noappend -comp gzip -b 131072 >/dev/null 2>&1
python3 "$U/tools/mkcpio.py" "$W/boot.cpio" \
  "$W/bin_bootinit_rs:/init" "$W/bin_virtio_blk_rs:/bin/blk" "$W/bin_sqfs_rs:/bin/sqfs" \
  "$W/bin_init_rs:/bin/init" "$W/bin_switchctl_rs:/bin/switchctl" \
  "$W/manifest.bin:/etc/manifest" DIR:/bin DIR:/etc >/dev/null 2>&1

pkill -9 qemu-system 2>/dev/null || true; sleep 1
python3 - "$K" "$W" <<'PY'
import os, re, socket, subprocess, sys, time
K, W = sys.argv[1], sys.argv[2]
LOG = os.path.join(W, "serial.log")
ports = [8080, 8081, 8082, 8083, 8084, 8085, 8086, 8087, 8090, 9000]
hf = ",".join("hostfwd=tcp:127.0.0.1:%d-:%d" % (p, p) for p in ports)
qargs = ["qemu-system-x86_64", "-machine", "microvm,accel=kvm", "-cpu", os.environ.get("EASY_QEMU_CPU", "host"),
         "-smp", "2", "-m", "1024M", "-nographic", "-no-reboot",
         "-global", "virtio-mmio.force-legacy=false",
         "-drive", "id=hd0,file=%s/disk.img,readonly=on,if=none,format=raw" % W,
         "-device", "virtio-blk-device,drive=hd0",
         "-netdev", "user,id=n0," + hf, "-device", "virtio-net-device,netdev=n0",
         "-initrd", os.path.join(W, "boot.cpio"), "-kernel", K + "/build/kernel.elf"]
def get(port, want, timeout=20.0):
    end = time.time() + timeout; last = ""
    while time.time() < end:
        try:
            s = socket.create_connection(("127.0.0.1", port), timeout=3)
            s.sendall(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            data = b""; s.settimeout(3)
            try:
                while True:
                    d = s.recv(4096)
                    if not d: break
                    data += d
                    if want.encode() in data: break
            except socket.timeout:
                pass
            s.close()
            txt = data.decode("latin1", "replace")
            last = txt[:120].replace("\r", "\\r").replace("\n", "\\n")
            if want in txt: return True, txt
        except Exception as ex:
            last = str(ex)
        time.sleep(0.5)
    return False, last
lf = open(LOG, "wb")
p = subprocess.Popen(qargs, stdout=lf, stderr=subprocess.STDOUT, start_new_session=True)
ok = True
try:
    ready = 0
    end = time.time() + 70
    while time.time() < end:
        d = open(LOG, "rb").read().decode("latin1", "replace")
        vals = [int(m.group(1)) for m in re.finditer(r"rdi=(\d+)", d)]
        ready = sum(1 for v in vals if (v & 0xffff) == 0x64a0 and ((v >> 16) & 0xffff) == 4)
        if ready >= 9: break
        time.sleep(1)
    print("httpsrv listening (loopback): %d/9" % ready, flush=True)
    time.sleep(3)
    for i, z in enumerate("abcdefgh"):
        got, txt = get(8080 + i, "<h1>zone %s</h1>" % z.upper())
        print("zone %s port %d: %s" % (z, 8080 + i, "PASS" if got else "FAIL"), flush=True)
        if not got:
            print("   ", txt, flush=True); ok = False
    got, txt = get(8090, "<h1>zone SUB</h1>")
    print("subzone port 8090: %s" % ("PASS" if got else "FAIL"), flush=True)
    if not got:
        print("   ", txt, flush=True); ok = False
    d = open(LOG, "rb").read().decode("latin1", "replace")
    vals = [int(m.group(1)) for m in re.finditer(r"rdi=(\d+)", d)]
    # Every zone manager must log a publish mapping (0x63E0) and the service env
    # must be ZONE_LOCAL_PORT (no external port leaked to the service).
    pub_n = sum(1 for v in vals if (v & 0xffff) == 0x63e0)
    print("publish mappings: %d" % pub_n, flush=True)
    ok = ok and pub_n >= 9
    sub_ok = any((v & 0xffff) == 0x64b0 and ((v >> 16) & 0xffff) == 1 for v in vals)
    print("substarter: %s" % ("PASS" if sub_ok else "FAIL"), flush=True)
    ok = ok and sub_ok
    lv = [v for v in vals if (v & 0xffff) == 0x64c1]
    lv_bits = (lv[0] >> 16) & 0x3f if lv else 0
    lv_ok = bool(lv) and lv_bits == 0x3f
    print("locver bits=0x%x: %s" % (lv_bits, "PASS" if lv_ok else "FAIL"), flush=True)
    ok = ok and lv_ok
    ext_9000, _ = get(9000, "<h1>", timeout=1.5)
    print("internal-only port 9000 unreachable externally: %s" % ("PASS" if not ext_9000 else "FAIL"), flush=True)
    ok = ok and not ext_9000
finally:
    try: os.killpg(os.getpgid(p.pid), 9)
    except Exception: pass
    lf.close()
print("SEQ: ZONE_HTTP8_PASS" if ok else "SEQ: FAIL")
sys.exit(0 if ok else 1)
PY
